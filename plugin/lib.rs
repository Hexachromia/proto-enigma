#![no_std]

// Spirit probe v3: plugin pelacak. Tidak mengubah apa pun di game, hanya mencatat ke log.
// 1) Mencari objek hunter dengan menelusuri pointer (sampai 3 tingkat) dari beberapa singleton.
// 2) Memantau memori objek hunter: setelah masa belajar, mencatat nilai yang berubah (kandidat Spirit Gauge).
// Baris log memakai error! supaya tetap tampil walau level log Forge diset "error".

extern crate alloc;

use alloc::vec::Vec;
use forge::log::prelude::*;
use forge::mt::object::MtObject;
use forge::singleton::SingletonManager;

const SCAN_EVERY: u32 = 240;
const MAX_SCAN_BYTES: usize = 0x20000;
const WARMUP: u32 = 600;
const MAX_LINES_PER_OFFSET: u8 = 12;
const MAX_LINES_PER_FRAME: u32 = 20;
const MAX_SEARCH_LOGS: u32 = 300;
const MAIN_IMAGE_SIZE: u32 = 0x2147000;
const MAIN_TEXT_SIZE: u32 = 0x13f1dec;

const ROOTS: [&str; 6] = ["sPlayer", "sEquip", "sHunterArts", "sGameControl", "sHitcheck", "sShell"];

struct Target {
    ptr: u32,
    words: usize,
    snap: Vec<u32>,
    changes: Vec<u16>,
    lines: Vec<u8>,
    start_frame: u32,
    learned: bool,
}

struct SpiritProbe {
    frames: u32,
    seen: Vec<(u32, u32)>,
    logs: u32,
    target: Option<Target>,
}

fn rd32(addr: u32) -> u32 {
    unsafe { core::ptr::read_unaligned(addr as *const u32) }
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn is_heap_ptr(w: u32) -> bool {
    w & 3 == 0 && w >= 0x1000_0000 && w < 0x3000_0000
}

// Heuristik: p menunjuk objek MT Framework jika vtable-nya ada di image main
// dan slot ke-5 vtable (get_dti) menunjuk ke kode di segmen text.
fn looks_like_object(p: u32) -> bool {
    if !is_heap_ptr(p) {
        return false;
    }
    let base = forge::mem::text_addr();
    let vt = rd32(p);
    if vt & 3 != 0 || vt < base || vt >= base + MAIN_IMAGE_SIZE {
        return false;
    }
    let f5 = rd32(vt + 20);
    f5 >= base && f5 < base + MAIN_TEXT_SIZE
}

fn obj_info(p: u32) -> Option<(&'static str, usize)> {
    if !looks_like_object(p) {
        return None;
    }
    let o = unsafe { &*(p as *const MtObject) };
    let d = o.dti();
    let dp = d as *const _ as u32;
    let base = forge::mem::text_addr();
    if dp < base || dp >= base + MAIN_IMAGE_SIZE {
        return None;
    }
    Some((d.name(), d.size()))
}

fn interesting(name: &str) -> bool {
    ["layer", "eapon", "gauge", "slash"].iter().any(|k| contains_ci(name, k))
}

fn scan(
    root: &str,
    base: u32,
    bytes: usize,
    depth: u32,
    seen: &mut Vec<(u32, u32)>,
    best: &mut Option<(u32, usize)>,
    logs: &mut u32,
) {
    let mut i = 0usize;
    while i + 4 <= bytes {
        let off = i as u32;
        i += 4;
        let w = rd32(base + off);
        if !is_heap_ptr(w) {
            continue;
        }
        if let Some((name, sz)) = obj_info(w) {
            let key = (base + off, w);
            if (depth == 0 || interesting(name)) && *logs < MAX_SEARCH_LOGS && !seen.contains(&key) {
                seen.push(key);
                *logs += 1;
                error!(
                    "[SP] {} d{} {:#x}+0x{:x} -> {:#x} {} size=0x{:x}",
                    root, depth, base, off, w, name, sz
                );
            }
            if contains_ci(name, "layer") && !name.starts_with('s') && sz >= 0x800 {
                let better = match *best {
                    Some((_, bs)) => sz > bs,
                    None => true,
                };
                if better {
                    *best = Some((w, sz));
                }
            }
        } else if depth < 2 {
            let n = if depth == 0 { 0x100 } else { 0x40 };
            scan(root, w, n, depth + 1, seen, best, logs);
        }
    }
}

fn acquire(seen: &mut Vec<(u32, u32)>, logs: &mut u32, f: u32) -> Option<Target> {
    let mut best: Option<(u32, usize)> = None;
    for root in ROOTS {
        if let Some(s) = SingletonManager::get_by_name(root) {
            let base = (&*s) as *const MtObject as u32;
            let size = s.dti().size();
            scan(root, base, size.min(0xA000), 0, seen, &mut best, logs);
        }
    }

    let (ptr, sz) = best?;
    let words = sz.min(MAX_SCAN_BYTES) / 4;
    let name = match obj_info(ptr) {
        Some((n, _)) => n,
        None => "?",
    };
    error!("[SP] f={} target {} at {:#x} size=0x{:x} (scan {} words)", f, name, ptr, sz, words);

    let mut snap: Vec<u32> = Vec::with_capacity(words);
    let mut shown = 0u32;
    for k in 0..words {
        let w = rd32(ptr + (k as u32) * 4);
        if shown < 100 {
            if let Some((n, s)) = obj_info(w) {
                shown += 1;
                error!("[SP]   obj+0x{:x} -> {:#x} {} size=0x{:x}", k * 4, w, n, s);
            }
        }
        snap.push(w);
    }

    let mut changes: Vec<u16> = Vec::with_capacity(words);
    changes.resize(words, 0);
    let mut lines: Vec<u8> = Vec::with_capacity(words);
    lines.resize(words, 0);

    Some(Target {
        ptr,
        words,
        snap,
        changes,
        lines,
        start_frame: f,
        learned: false,
    })
}

fn diff(t: &mut Target, f: u32) {
    if !t.learned && f.wrapping_sub(t.start_frame) >= WARMUP {
        t.learned = true;
        let mut noisy = 0u32;
        for i in 0..t.words {
            if t.changes[i] >= 3 {
                t.lines[i] = 255;
                noisy += 1;
            } else {
                t.changes[i] = 0;
            }
        }
        error!("[SP] f={} warm-up done, noisy offsets={}", f, noisy);
    }

    let mut printed = 0u32;
    for i in 0..t.words {
        let v = rd32(t.ptr + (i as u32) * 4);
        let old = t.snap[i];
        if v == old {
            continue;
        }
        t.snap[i] = v;
        t.changes[i] = t.changes[i].saturating_add(1);
        if !t.learned || t.lines[i] >= MAX_LINES_PER_OFFSET || printed >= MAX_LINES_PER_FRAME {
            continue;
        }
        t.lines[i] += 1;
        printed += 1;
        error!(
            "[SP] f={} +0x{:x} {:#010x} -> {:#010x} (f32 {})",
            f,
            i * 4,
            old,
            v,
            f32::from_bits(v)
        );
    }
}

#[forge::plugin]
impl forge::Plugin for SpiritProbe {
    const NAME: &'static str = "Spirit probe";

    fn new() -> Self {
        error!("[SP] v3 loaded");
        Self {
            frames: 0,
            seen: Vec::new(),
            logs: 0,
            target: None,
        }
    }

    fn on_update(&mut self, _dt: f32) {
        self.frames = self.frames.saturating_add(1);
        let f = self.frames;

        if f % SCAN_EVERY == 0 {
            let mut drop_target = false;
            if let Some(t) = &self.target {
                match obj_info(t.ptr) {
                    Some((n, _)) if contains_ci(n, "layer") => {}
                    _ => drop_target = true,
                }
            }
            if drop_target {
                error!("[SP] f={} target lost", f);
                self.target = None;
            }
            if self.target.is_none() {
                self.target = acquire(&mut self.seen, &mut self.logs, f);
            }
        }

        if let Some(t) = &mut self.target {
            diff(t, f);
        }
    }
}
