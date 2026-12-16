#![no_std]

// Spirit probe v8: plugin pelacak. Tidak mengubah apa pun di game, hanya mencatat ke log.
// Aman: tidak memanggil fungsi game dan tidak ada panggilan virtual. Hanya membaca memori.
// Tambahan v8: mencatat dua variabel global game yang dipakai plugin Monado untuk menemukan
// objek senjata (offset 0x18509e8 dan 0x188a0d4 dari text_addr), beserta vtable objeknya.
// Fokus: objek hunter (alamatnya ada di sPlayer+0x1c, vtable 0x194cf64 di build ini) dan objek-objek
// yang ditunjuk olehnya (senjata, dsb). Spirit Gauge diduga ada di salah satunya.
// Baris log memakai error! supaya tetap tampil walau level log Forge diset "error".

extern crate alloc;

use alloc::vec::Vec;
use forge::log::prelude::*;
use forge::mt::object::MtObject;
use forge::singleton::SingletonManager;

const BUILD_AT_FRAME: u32 = 120;
const SCAN_EVERY: u32 = 30;
const TICK_EVERY: u32 = 300;
const MAX_TARGETS: usize = 24;
const WIN_WORDS: usize = 0x400; // 0x1000 byte per objek
const CHILD_SCAN_WORDS: usize = 0x400;
const NOISY_CHANGES: u16 = 120;
const MAX_LINES_PER_OFFSET: u8 = 24;
const MAX_LINES_PER_FRAME: u32 = 40;

// Rentang alamat heap dan rentang program utama (tempat vtable berada).
const HEAP_LO: u32 = 0x0800_0000;
const HEAP_HI: u32 = 0x1e00_0000;
const IMG_LO: u32 = 0x0020_0000;
const IMG_HI: u32 = 0x0240_0000;

const GLOBAL_A: u32 = 0x0185_09e8;
const GLOBAL_B: u32 = 0x0188_a0d4;
const HUNTER_SLOT: u32 = 0x1c; // sPlayer+0x1c
const HUNTER_VTBL: u32 = 0x0194_cf64;

struct Target {
    id: u32,
    ptr: u32,
    snap: Vec<u32>,
    changes: Vec<u16>,
    lines: Vec<u8>,
}

struct SpiritProbe {
    frames: u32,
    player_base: u32,
    hunter: u32,
    hunter_since: u32,
    next_id: u32,
    ga: u32,
    gb: u32,
    targets: Vec<Target>,
}

fn rd32(addr: u32) -> u32 {
    unsafe { core::ptr::read_unaligned(addr as *const u32) }
}

fn looks_like_object(p: u32) -> bool {
    if p & 3 != 0 || p < HEAP_LO || p >= HEAP_HI {
        return false;
    }
    let vt = rd32(p);
    vt & 3 == 0 && vt >= IMG_LO && vt < IMG_HI
}

fn add_target(targets: &mut Vec<Target>, next_id: &mut u32, p: u32, why: &str, f: u32) {
    if targets.len() >= MAX_TARGETS || targets.iter().any(|t| t.ptr == p) {
        return;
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
        "[SP] f={} target T{} {} -> {:#x} vtbl={:#x}",
        f,
        id,
        why,
        p,
        rd32(p)
    );
    targets.push(Target {
        id,
        ptr: p,
        snap,
        changes,
        lines,
    });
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
        error!("[SP] v8 loaded");
        Self {
            frames: 0,
            player_base: 0,
            hunter: 0,
            hunter_since: 0,
            next_id: 0,
            ga: 0,
            gb: 0,
            targets: Vec::new(),
        }
    }

    fn on_update(&mut self, _dt: f32) {
        self.frames = self.frames.saturating_add(1);
        let f = self.frames;

        if self.player_base == 0 {
            if f >= BUILD_AT_FRAME {
                if let Some(s) = SingletonManager::get_by_name("sPlayer") {
                    self.player_base = (&*s) as *const MtObject as u32;
                    error!("[SP] sPlayer at {:#x}", self.player_base);
                }
            }
            return;
        }

        if f % SCAN_EVERY == 0 {
            let p = rd32(self.player_base + HUNTER_SLOT);
            if p != self.hunter {
                if self.hunter != 0 {
                    error!("[SP] f={} hunter gone/changed ({:#x} -> {:#x})", f, self.hunter, p);
                }
                self.targets.clear();
                self.hunter = 0;
                if p & 3 == 0 && p >= HEAP_LO && p < HEAP_HI && rd32(p) == HUNTER_VTBL {
                    self.hunter = p;
                    self.hunter_since = f;
                    add_target(&mut self.targets, &mut self.next_id, p, "HUNTER sPlayer+0x1c", f);
                }
            }
            // Objek turunan (senjata dsb) dibuat beberapa frame setelah hunter muncul:
            // cari terus selama 10 detik pertama.
            if self.hunter != 0 && f - self.hunter_since <= 600 {
                for k in 0..CHILD_SCAN_WORDS {
                    let c = rd32(self.hunter + (k as u32) * 4);
                    if looks_like_object(c) {
                        add_target(
                            &mut self.targets,
                            &mut self.next_id,
                            c,
                            "child of hunter",
                            f,
                        );
                    }
                }
            }
        }
        if f % 10 == 0 {
            let base = forge::mem::text_addr();
            let a = rd32(base + GLOBAL_A);
            let b = rd32(base + GLOBAL_B);
            if a != self.ga || b != self.gb {
                self.ga = a;
                self.gb = b;
                let va = if looks_like_object(a) { rd32(a) } else { 0 };
                let vb = if looks_like_object(b) { rd32(b) } else { 0 };
                error!(
                    "[SP] f={} globalA={:#x} vtbl={:#x} globalB={:#x} vtbl={:#x} hunter={:#x}",
                    f, a, va, b, vb, self.hunter
                );
            }
        }
        if f % TICK_EVERY == 0 {
            error!(
                "[SP] tick f={} hunter={:#x} targets={}",
                f,
                self.hunter,
                self.targets.len()
            );
        }

        let mut budget = MAX_LINES_PER_FRAME;
        for t in self.targets.iter_mut() {
            diff_target(t, f, &mut budget);
        }
    }
}
