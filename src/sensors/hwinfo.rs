//! Optional fallback: read CPU temperature from HWiNFO64 Shared Memory (`Global\HWiNFO_SENS_SM2`).
//! Requires zero elevation if user already runs HWiNFO64 with Shared Memory Support enabled.

use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
};

#[repr(C, packed)]
struct HwinfoHeader {
    signature: u32,
    version: u32,
    revision: u32,
    poll_time: i64,
    offset_of_sensor_section: u32,
    size_of_sensor_element: u32,
    num_sensor_elements: u32,
    offset_of_reading_section: u32,
    size_of_reading_element: u32,
    num_reading_elements: u32,
}

#[repr(C, packed)]
struct HwinfoReading {
    reading_type: u32, // 1 = Temp, 2 = Voltage, 3 = Fan, 4 = Current, 5 = Power, 6 = Clock, 7 = Usage
    sensor_index: u32,
    reading_id: u32,
    label_orig: [u8; 128],
    label_user: [u8; 128],
    unit: [u8; 16],
    value: f64,
    value_min: f64,
    value_max: f64,
    value_avg: f64,
}

fn cstr_from_fixed(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

pub fn read_cpu_temp_c() -> Option<f32> {
    unsafe {
        let name: Vec<u16> = "Global\\HWiNFO_SENS_SM2\0".encode_utf16().collect();
        let handle = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())).ok()?;
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            let _ = CloseHandle(handle);
            return None;
        }

        let base = view.Value as *const u8;
        let hdr = &*(base as *const HwinfoHeader);
        let sig = hdr.signature;
        let mut best: Option<(i32, f32)> = None;

        // Signature "HWiS" = 0x53695748
        if sig == 0x5369_5748 {
            let offset = hdr.offset_of_reading_section as usize;
            let elem_size = hdr.size_of_reading_element as usize;
            let count = (hdr.num_reading_elements as usize).min(2048);

            if elem_size >= std::mem::size_of::<HwinfoReading>() {
                for i in 0..count {
                    let ptr = base.add(offset + i * elem_size) as *const HwinfoReading;
                    let r = &*ptr;
                    let rtype = r.reading_type;
                    if rtype != 1 {
                        continue; // Temperature only
                    }
                    let val = r.value as f32;
                    if !(5.0..=130.0).contains(&val) {
                        continue;
                    }
                    let label = cstr_from_fixed(&r.label_orig).to_ascii_lowercase();
                    let priority = if label.contains("cpu (tctl/tdie)") || label == "cpu tctl/tdie" {
                        100
                    } else if label.contains("cpu package") {
                        90
                    } else if label.contains("cpu die") || label.contains("tdie") {
                        80
                    } else if label.contains("cpu") && !label.contains("gpu") {
                        50
                    } else {
                        0
                    };
                    if priority > 0 && best.map_or(true, |(p, _)| priority > p) {
                        best = Some((priority, val));
                    }
                }
            }
        }

        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(handle);
        best.map(|(_, t)| t)
    }
}
