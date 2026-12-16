#![no_std]

// Spirit probe v4: plugin pelacak. Tidak mengubah apa pun di game, hanya mencatat ke log.
// Aman: tidak menelusuri pointer dan tidak memanggil fungsi game. Hanya membaca memori
// dari beberapa singleton yang pasti valid, lalu mencatat nilai yang berubah (kandidat Spirit Gauge).
// Baris log memakai error! supaya tetap tampil walau level log Forge diset "error".

extern crate alloc;

use alloc::vec::Vec;
use forge::log::prelude::*;
use forge::mt::object::MtObject;
use forge::singleton::SingletonManager;

const BUILD_AT_FRAME: u32 = 120;
const MAX_BYTES: usize = 0xA000;
const NOISY_CHANGES: u16 = 60;
const MAX_LINES_PER_OFFSET: u8 = 16;
const MAX_LINES_PER_FRAME: u32 = 30;

const ROOTS: [&str; 7] = [
    "sPlayer",
    "sUI",
    "sUIObject",
    "sEquip",
    "sHunterArts",
    "sHitcheck",
    "sGameControl",
];

struct Watch {
    name: &'static str,
    base: u32,
    words: usize,
    snap: Vec<u32>,
    changes: Vec<u16>,
    lines: Vec<u8>,
}

struct SpiritProbe {
    frames: u32,
    built: bool,
    watches: Vec<Watch>,
}

fn rd32(addr: u32) -> u32 {
    unsafe { core::ptr::read_unaligned(addr as *const u32) }
}

fn build_watches() -> Vec<Watch> {
    let mut v: Vec<Watch> = Vec::new();
    for root in ROOTS {
        if let Some(s) = SingletonManager::get_by_name(root) {
            let base = (&*s) as *const MtObject as u32;
            let size = s.dti().size().min(MAX_BYTES);
            let words = size / 4;

            let mut snap: Vec<u32> = Vec::with_capacity(words);
            for k in 0..words {
                snap.push(rd32(base + (k as u32) * 4));
            }
            let mut changes: Vec<u16> = Vec::with_capacity(words);
            changes.resize(words, 0);
            let mut lines: Vec<u8> = Vec::with_capacity(words);
            lines.resize(words, 0);

            error!("[SP] watch {} at {:#x} size=0x{:x}", root, base, size);
            v.push(Watch {
                name: root,
                base,
                words,
                snap,
                changes,
                lines,
            });
        } else {
            error!("[SP] singleton {} not found", root);
        }
    }
    v
}

fn diff_watch(w: &mut Watch, f: u32, budget: &mut u32) {
    for i in 0..w.words {
        let v = rd32(w.base + (i as u32) * 4);
        let old = w.snap[i];
        if v == old {
            continue;
        }
        w.snap[i] = v;
        w.changes[i] = w.changes[i].saturating_add(1);
        if w.changes[i] >= NOISY_CHANGES {
            w.lines[i] = 255;
        }
        if w.lines[i] >= MAX_LINES_PER_OFFSET || *budget == 0 {
            continue;
        }
        w.lines[i] += 1;
        *budget -= 1;
        error!(
            "[SP] f={} {}+0x{:x} {:#010x} -> {:#010x} (f32 {})",
            f,
            w.name,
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
        error!("[SP] v4 loaded");
        Self {
            frames: 0,
            built: false,
            watches: Vec::new(),
        }
    }

    fn on_update(&mut self, _dt: f32) {
        self.frames = self.frames.saturating_add(1);
        let f = self.frames;

        if !self.built {
            if f >= BUILD_AT_FRAME {
                self.watches = build_watches();
                self.built = true;
            }
            return;
        }

        let mut budget = MAX_LINES_PER_FRAME;
        for w in self.watches.iter_mut() {
            diff_watch(w, f, &mut budget);
        }
    }
}
