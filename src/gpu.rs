//! GPU load and video memory, read the way Task Manager does: the "GPU Engine" and "GPU Adapter Memory"
//! performance counters (PDH) and the display adapter's memory size from the registry. No WMI, no PowerShell.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W,
    PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_ANY};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Every instance of one counter: (instance name, value).
fn values(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    // SAFETY: the two-call pattern PDH documents: ask for the size, then fill a buffer at least that large
    // (u64-aligned for the item structs); names point into that buffer and are read before it is dropped.
    unsafe {
        let (mut size, mut count) = (0u32, 0u32);
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut()) != PDH_MORE_DATA || size == 0 {
            return out;
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, items) != 0 {
            return out;
        }
        for i in 0..count as usize {
            let it = &*items.add(i);
            if it.FmtValue.CStatus > 1 || it.szName.is_null() {
                continue;
            }
            let mut len = 0;
            while *it.szName.add(len) != 0 {
                len += 1;
            }
            let name = String::from_utf16_lossy(std::slice::from_raw_parts(it.szName, len));
            out.push((name, it.FmtValue.Anonymous.doubleValue));
        }
    }
    out
}

/// The largest dedicated video memory of the display adapters, in bytes (0 when unknown).
fn vram_total() -> u64 {
    let mut best = 0u64;
    for i in 0..16 {
        let key = wide(&format!("SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e968-e325-11ce-bfc1-08002be10318}}\\{i:04}"));
        for name in ["HardwareInformation.qwMemorySize", "HardwareInformation.MemorySize"] {
            let val = wide(name);
            let mut data = [0u8; 8];
            let mut len = 8u32;
            // SAFETY: an 8-byte buffer with its size; values longer than that fail and are skipped.
            let ok = unsafe {
                RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), val.as_ptr(), RRF_RT_ANY, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut len)
            } == 0;
            if ok && (len == 8 || len == 4) {
                let v = if len == 8 { u64::from_le_bytes(data) } else { u32::from_le_bytes(data[..4].try_into().unwrap()) as u64 };
                best = best.max(v);
                break;
            }
        }
    }
    best
}

/// "pid_12_luid_0x0_0x1658d_phys_0_eng_3_engtype_3D" -> "luid_0x0_0x1658d_phys_0|3D": one adapter's engine type.
fn engine_key(instance: &str) -> Option<String> {
    let luid = &instance[instance.find("luid_")?..];
    let adapter = &luid[..luid.find("_eng_")?];
    let kind = &instance[instance.rfind("engtype_")? + 8..];
    Some(format!("{adapter}|{kind}"))
}

pub struct Gpu {
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    memory: PDH_HCOUNTER,
    total: u64,
    read: Instant,
    /// Load of the busiest engine type on the busiest adapter, percent (what Task Manager shows as "GPU").
    pub load: f64,
    /// Dedicated video memory in use on the adapter that uses the most, bytes.
    pub used: u64,
}

// SAFETY: the PDH handles are only used from the thread that owns the Gpu.
unsafe impl Send for Gpu {}

impl Gpu {
    pub fn new() -> Option<Self> {
        let mut query: PDH_HQUERY = std::ptr::null_mut();
        let (mut engines, mut memory): (PDH_HCOUNTER, PDH_HCOUNTER) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: handles written by PDH; the query is closed in Drop (or here when a counter is missing).
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return None;
            }
            let ok = PdhAddEnglishCounterW(query, wide("\\GPU Engine(*)\\Utilization Percentage").as_ptr(), 0, &mut engines) == 0
                && PdhAddEnglishCounterW(query, wide("\\GPU Adapter Memory(*)\\Dedicated Usage").as_ptr(), 0, &mut memory) == 0;
            if !ok {
                PdhCloseQuery(query);
                return None;
            }
            // A rate counter needs a first sample to compare against.
            PdhCollectQueryData(query);
        }
        Some(Gpu { query, engines, memory, total: vram_total(), read: Instant::now(), load: 0.0, used: 0 })
    }

    /// Refreshes the numbers at most every 2 s (the engine counter has hundreds of instances).
    pub fn sample(&mut self) {
        if self.read.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.read = Instant::now();
        // SAFETY: the query handle is valid for the life of self.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return;
        }
        let mut per: HashMap<String, f64> = HashMap::new();
        for (name, v) in values(self.engines) {
            if let Some(k) = engine_key(&name) {
                *per.entry(k).or_default() += v;
            }
        }
        self.load = per.values().copied().fold(0.0, f64::max).clamp(0.0, 100.0);
        self.used = values(self.memory).into_iter().map(|(_, v)| v.max(0.0) as u64).max().unwrap_or(0);
    }

    pub fn total(&self) -> u64 {
        self.total
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: closed once, here.
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_group_by_adapter_and_type() {
        assert_eq!(engine_key("pid_1234_luid_0x00000000_0x0001658D_phys_0_eng_0_engtype_3D").as_deref(), Some("luid_0x00000000_0x0001658D_phys_0|3D"));
        assert_eq!(engine_key("pid_9_luid_0x0_0x1_phys_0_eng_12_engtype_VideoDecode").as_deref(), Some("luid_0x0_0x1_phys_0|VideoDecode"));
        assert_eq!(engine_key("something else"), None);
    }

    #[test]
    fn reads_this_machine() {
        let Some(mut g) = Gpu::new() else { return };
        g.read = Instant::now() - Duration::from_secs(3);
        std::thread::sleep(Duration::from_millis(300));
        g.sample();
        assert!((0.0..=100.0).contains(&g.load));
        if g.total() > 0 {
            assert!(g.used <= g.total() * 2, "used {} of {}", g.used, g.total());
        }
    }
}
