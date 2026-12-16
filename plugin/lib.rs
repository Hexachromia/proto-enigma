#![no_std]

// Spirit probe v6: plugin pelacak. Tidak mengubah apa pun di game, hanya mencatat ke log.
// Aman: tidak memanggil fungsi game dan tidak ada panggilan virtual. Hanya membaca memori.
// Versi 6: pointer yang sudah ada saat game baru jalan (tabel statis) diabaikan; hanya objek
// BARU (mis. hunter yang muncul saat quest mulai) yang dipantau, dan dibuang saat dilepas.
// Cara kerja: cari pointer di dalam singleton yang menunjuk ke sesuatu yang mirip objek game
// (kata pertamanya adalah alamat vtable di dalam program utama), lalu pantau isi objek itu.
// Spirit Gauge diduga ada di objek hunter, bukan di singleton.
// Baris log memakai error! supaya tetap tampil walau level log Forge diset "error".

extern crate alloc;

use alloc::vec::Vec;
use forge::log::prelude::*;
use forge::mt::object::MtObject;
use forge::singleton::SingletonManager;

const BUILD_AT_FRAME: u32 = 120;
const MAX_BYTES: usize = 0xA000;
const SCAN_EVERY: u32 = 30;
const TICK_EVERY: u32 = 300;
const MAX_TARGETS: usize = 40;
const WIN_WORDS: usize = 0x400; // 0x1000 byte per objek
const NOISY_CHANGES: u16 = 40;
const MAX_LINES_PER_OFFSET: u8 = 8;
const MAX_LINES_PER_FRAME: u32 = 40;

// Rentang alamat heap dan rentang program utama (tempat vtable berada).
const HEAP_LO: u32 = 0x0800_0000;
const HEAP_HI: u32 = 0x1e00_0000;
const IMG_LO: u32 = 0x0020_0000;
const IMG_HI: u32 = 0x0240_0000;

const ROOTS: [&str; 6] = [
    "sPlayer",
    "sUI",
    "sUIObject",
    "sEquip",
    "sHunterArts",
    "sGameControl",
];

struct Root {
    name: &'static str,
    base: u32,
    words: usize,
}

struct Target {
    id: u32,
    ptr: u32,
    slot: u32,
    snap: Vec<u32>,
    changes: Vec<u16>,
    lines: Vec<u8>,
}

struct SpiritProbe {
    frames: u32,
    built: bool,
    full_warned: bool,
    roots: Vec<Root>,
    targets: Vec<Target>,
    baseline: Vec<u32>,
    baseline_done: bool,
    next_id: u32,
}

fn rd32(addr: u32) -> u32 {
    unsafe { core::ptr::read_unaligned(addr as *const u32) }
}

fn build_roots() -> Vec<Root> {
    let mut v: Vec<Root> = Vec::new();
    for root in ROOTS {
        if let Some(s) = SingletonManager::get_by_name(root) {
            let base = (&*s) as *const MtObject as u32;
            let size = s.dti().size().min(MAX_BYTES);
            error!("[SP] root {} at {:#x} size=0x{:x}", root, base, size);
            v.push(Root {
                name: root,
                base,
                words: size / 4,
            });
        } else {
            error!("[SP] singleton {} not found", root);
        }
    }
    v
}

fn scan_roots(
    roots: &[Root],
    targets: &mut Vec<Target>,
    baseline: &mut Vec<u32>,
    baseline_done: &mut bool,
    next_id: &mut u32,
    f: u32,
    full_warned: &mut bool,
) {
    // Buang target yang objeknya sudah dilepas (slot sumbernya tidak lagi menunjuk ke sana).
    targets.retain(|t| rd32(t.slot) == t.ptr);

    for r in roots.iter() {
        for i in 0..r.words {
            let slot = r.base + (i as u32) * 4;
            let p = rd32(slot);
            if p & 3 != 0 || p < HEAP_LO || p >= HEAP_HI {
                continue;
            }
            if !*baseline_done {
                // Scan pertama: catat semua pointer yang sudah ada (tabel statis), jangan dipantau.
                if !baseline.contains(&p) {
                    baseline.push(p);
                }
                continue;
            }
            if baseline.contains(&p) || targets.iter().any(|t| t.ptr == p) {
                continue;
            }
            let vt = rd32(p);
            if vt & 3 != 0 || vt < IMG_LO || vt >= IMG_HI {
                continue;
            }
            if targets.len() >= MAX_TARGETS {
                if !*full_warned {
                    *full_warned = true;
                    error!("[SP] f={} target list full ({})", f, MAX_TARGETS);
                }
                continue;
            }
            let mut snap: Vec<u32> = Vec::with_capacity(WIN_WORDS);
            for k in 0..WIN_WORDS {
                snap.push(rd32(p + (k as u32) * 4));
            }
            let mut changes: Vec<u16> = Vec::with_capacity(WIN_WORDS);
            changes.resize(WIN_WORDS, 0);
            let mut lines: Vec<u8> = Vec::with_capacity(WIN_WORDS);
            lines.resize(WIN_WORDS, 0);
            let id = *next_id;
            *next_id += 1;
            error!(
                "[SP] f={} target T{} from {}+0x{:x} -> {:#x} vtbl={:#x}",
                f,
                id,
                r.name,
                i * 4,
                p,
                vt
            );
            targets.push(Target {
                id,
                ptr: p,
                slot,
                snap,
                changes,
                lines,
            });
        }
    }
    *baseline_done = true;
}

fn diff_target(t: &mut Target, f: u32, budget: &mut u32) {
    for i in 0..WIN_WORDS {
        let v = rd32(t.ptr + (i as u32) * 4);
        let old = t.snap[i];
        if v == old {
            continue;
        }
        t.snap[i] = v;
        t.changes[i] = t.changes[i].saturating_add(1);
        if t.changes[i] >= NOISY_CHANGES {
            t.lines[i] = 255;
        }
        if t.lines[i] >= MAX_LINES_PER_OFFSET || *budget == 0 {
            continue;
        }
        t.lines[i] += 1;
        *budget -= 1;
        error!(
            "[SP] f={} T{}+0x{:x} {:#010x} -> {:#010x} (f32 {})",
            f,
            t.id,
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
        error!("[SP] v6 loaded");
        Self {
            frames: 0,
            built: false,
            full_warned: false,
            roots: Vec::new(),
            targets: Vec::new(),
            baseline: Vec::new(),
            baseline_done: false,
            next_id: 0,
        }
    }

    fn on_update(&mut self, _dt: f32) {
        self.frames = self.frames.saturating_add(1);
        let f = self.frames;

        if !self.built {
            if f >= BUILD_AT_FRAME {
                self.roots = build_roots();
                self.built = true;
            }
            return;
        }

        if f % SCAN_EVERY == 0 {
            scan_roots(
                &self.roots,
                &mut self.targets,
                &mut self.baseline,
                &mut self.baseline_done,
                &mut self.next_id,
                f,
                &mut self.full_warned,
            );
        }
        if f % TICK_EVERY == 0 {
            error!(
                "[SP] tick f={} targets={} baseline={}",
                f,
                self.targets.len(),
                self.baseline.len()
            );
        }

        let mut budget = MAX_LINES_PER_FRAME;
        for t in self.targets.iter_mut() {
            diff_target(t, f, &mut budget);
        }
    }
}
