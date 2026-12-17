#![no_std]

// Spirit probe v9: plugin pelacak. Tidak mengubah apa pun di game, hanya mencatat ke log.
// Aman: tidak memanggil fungsi game dan tidak ada panggilan virtual. Hanya membaca memori.
// Tujuan: mengintip "kolam efek" milik manajer efek global game (objek di GLOBAL_A):
//   - daftar PEL yang terdaftar (kita cari yang namanya memuat w07),
//   - setiap efek hidup baru: nomor layer, pemilik, tipe.
// Dari situ kita tahu efek Long Sword (mis. Spirit Slash) dipasang ke objek apa dan dengan layer berapa.
// Baris log memakai error! supaya tetap tampil walau level log Forge diset "error".

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use forge::log::prelude::*;
use forge::mt::object::MtObject;
use forge::singleton::SingletonManager;

const GLOBAL_A: u32 = 0x0185_09e8; // pointer ke manajer efek (offset dari text_addr)
const MGR_VT: u32 = 0x0173_1534; // vtable manajer efek (offset dari text_addr)
const EFFECT_VT: u32 = 0x0173_1578; // vtable objek efek (offset dari text_addr)

const POOL_BITS: u32 = 0x88; // 5 kata bitmask
const POOL_ARR: u32 = 0x2f0; // larik 0x90 pointer efek
const PEL_COUNT: u32 = 0x5c;
const PEL_ARR: u32 = 0x60;

const BUILD_AT_FRAME: u32 = 120;
const SCAN_EVERY: u32 = 5;
const PEL_EVERY: u32 = 300;
const TICK_EVERY: u32 = 600;
const MAX_LINES_PER_SCAN: u32 = 24;

const HEAP_LO: u32 = 0x0800_0000;
const HEAP_HI: u32 = 0x1e00_0000;
const IMG_LO: u32 = 0x0020_0000;
const IMG_HI: u32 = 0x0240_0000;

struct SpiritProbe {
    frames: u32,
    player_base: u32,
    hunter: u32,
    seen: Vec<u32>,
    pel_logged: Vec<u32>,
    pel_total_logged: bool,
}

fn rd32(addr: u32) -> u32 {
    unsafe { core::ptr::read_unaligned(addr as *const u32) }
}

fn rd8(addr: u32) -> u8 {
    unsafe { core::ptr::read_unaligned(addr as *const u8) }
}

fn in_heap(p: u32) -> bool {
    p & 3 == 0 && p >= HEAP_LO && p < HEAP_HI
}

fn looks_like_object(p: u32) -> bool {
    if !in_heap(p) {
        return false;
    }
    let vt = rd32(p);
    vt & 3 == 0 && vt >= IMG_LO && vt < IMG_HI
}

// Nama resource ada di res+8 (teks 64 byte). Kembalikan None bila bukan teks yang masuk akal.
fn read_name(res: u32) -> Option<String> {
    let mut s = String::new();
    for i in 0..64u32 {
        let c = rd8(res + 8 + i);
        if c == 0 {
            break;
        }
        if c < 0x20 || c > 0x7e {
            return None;
        }
        s.push(c as char);
    }
    if s.len() < 3 {
        None
    } else {
        Some(s)
    }
}

#[forge::plugin]
impl forge::Plugin for SpiritProbe {
    const NAME: &'static str = "Spirit probe";

    fn new() -> Self {
        error!("[SP] v9 loaded");
        Self {
            frames: 0,
            player_base: 0,
            hunter: 0,
            seen: Vec::new(),
            pel_logged: Vec::new(),
            pel_total_logged: false,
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

        let base = forge::mem::text_addr();

        // Pantau hunter supaya bisa dibandingkan dengan pemilik efek.
        if f % 30 == 0 {
            let p = rd32(self.player_base + 0x1c);
            let h = if looks_like_object(p) && rd32(p) == 0x0194_cf64 { p } else { 0 };
            if h != self.hunter {
                self.hunter = h;
                error!("[SP] f={} hunter={:#x}", f, h);
            }
        }

        let sl = rd32(base + GLOBAL_A);
        if !looks_like_object(sl) || rd32(sl) != base + MGR_VT {
            if f % TICK_EVERY == 0 {
                error!("[SP] tick f={} manager not ready (sl={:#x})", f, sl);
            }
            return;
        }

        // Daftar PEL terdaftar: catat yang namanya memuat "w07".
        if f % PEL_EVERY == 0 {
            let cnt = rd32(sl + PEL_COUNT);
            let arr = rd32(sl + PEL_ARR);
            if cnt > 0 && cnt < 4096 && in_heap(arr) {
                if !self.pel_total_logged {
                    self.pel_total_logged = true;
                    error!("[SP] f={} pel count={} arr={:#x} entries at {:#x}", f, cnt, arr, rd32(sl + 0x64));
                }
                for i in 0..cnt {
                    let res = rd32(arr + i * 4);
                    if !looks_like_object(res) || self.pel_logged.contains(&res) {
                        continue;
                    }
                    if let Some(name) = read_name(res) {
                        if name.contains("w07") || name.contains("monado") {
                            self.pel_logged.push(res);
                            error!("[SP] f={} pel idx={} res={:#x} name={}", f, i, res, name);
                        }
                    }
                }
            }
        }

        // Kolam efek hidup: catat efek baru.
        if f % SCAN_EVERY == 0 {
            let mut cur: Vec<u32> = Vec::new();
            let mut lines = 0u32;
            for w in 0..5u32 {
                let bits = rd32(sl + POOL_BITS + w * 4);
                for b in 0..32u32 {
                    if (bits >> b) & 1 == 0 {
                        continue;
                    }
                    let idx = w * 32 + b;
                    if idx >= 0x90 {
                        continue;
                    }
                    let obj = rd32(sl + POOL_ARR + idx * 4);
                    if !looks_like_object(obj) || rd32(obj) != base + EFFECT_VT {
                        continue;
                    }
                    cur.push(obj);
                    if self.seen.contains(&obj) || lines >= MAX_LINES_PER_SCAN {
                        continue;
                    }
                    lines += 1;
                    let owner = rd32(obj + 0x140);
                    let ovt = if looks_like_object(owner) { rd32(owner) } else { 0 };
                    error!(
                        "[SP] f={} effect idx={} obj={:#x} layer={} owner={:#x} ownervtbl={:#x} t34={:#x} st={} hunter={:#x}",
                        f,
                        idx,
                        obj,
                        rd32(obj + 0x1b4),
                        owner,
                        ovt,
                        rd32(obj + 0x34),
                        rd8(obj + 0x30),
                        self.hunter
                    );
                }
            }
            self.seen = cur;
        }

        if f % TICK_EVERY == 0 {
            error!("[SP] tick f={} live={} hunter={:#x}", f, self.seen.len(), self.hunter);
        }
    }
}
