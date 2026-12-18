#![no_std]

// Spirit probe v14 (layer dibaca dari file teks sp_layers.txt): TES MEMUNCULKAN EFEK. Plugin ini MEMANGGIL fungsi pembuat efek milik game
// (meniru cara plugin Monado) untuk memunculkan layer efek bawaan Long Sword (PEL w07_000, layer 100
// lalu 101) milik hunter. Hanya dipanggil beberapa kali, dan tiap langkah dicatat ke log.
// Tujuan: mengintip "kolam efek" milik manajer efek global game (objek di GLOBAL_A):
//   - daftar PEL yang terdaftar (kita cari yang namanya memuat w07),
//   - setiap efek hidup baru: nomor layer, pemilik, tipe.
// Dari situ kita tahu efek Long Sword (mis. Spirit Slash) dipasang ke objek apa dan dengan layer berapa.
// Baris log memakai error! supaya tetap tampil walau level log Forge diset "error".

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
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

// Fungsi game (offset dari text_addr), diambil dari plugin Monado.
const FN_SPAWN: u32 = 0x0004_0978; // buat efek: (entry, 2, layerId, params, 0) -> objek efek
const FN_PARAM_INIT: u32 = 0x0004_0b10; // isi awal struktur parameter
const FN_PARAM_DROP: u32 = 0x0004_0b50; // bereskan struktur parameter
const FN_OWNER_INFO: u32 = 0x0006_be88; // (hunter) -> nilai untuk params+0xd0
const OWNER_OFF: u32 = 0xfd0; // pemilik efek = hunter + 0xfd0
const SPAWN_FIRST_FRAME: u32 = 300; // frame setelah hunter muncul
const CFG_EVERY: u32 = 120;
const SPAWN_GAP: u32 = 240;
const LIFE_MAX: u32 = 1800;

const FN_MGR_PTR: u32 = 0x0212_6a64; // penunjuk ke manajer sumber daya (offset dari text_addr)
const DTI_ARC: u32 = 0x0212_4df0; // DTI yang dipakai plugin Monado untuk memuat arc
static ARC_PATH: &[u8] = b"arc/forge/spiritaura\0";
type LoadFn = extern "C" fn(u32, u32, *const u8, u32) -> u32;
const FN_PEL_REGISTER: u32 = 0x0032_68d8; // (sl, pelRes) -> entry; daftarkan PEL ke tabel global
type RegFn = extern "C" fn(u32, u32) -> u32;
const BUILD_AT_FRAME: u32 = 120;
const SCAN_EVERY: u32 = 5;
const PEL_EVERY: u32 = 120;
const TICK_EVERY: u32 = 600;
const MAX_LINES_PER_SCAN: u32 = 24;

const HEAP_LO: u32 = 0x0800_0000;
const HEAP_HI: u32 = 0x4000_0000;
const IMG_LO: u32 = 0x0020_0000;
const IMG_HI: u32 = 0x0240_0000;

#[repr(C, align(16))]
struct Params([u32; 0x100]);

type SpawnFn = extern "C" fn(u32, u32, u32, *mut u32, u32) -> u32;
type ParamFn = extern "C" fn(*mut u32);
type OwnerFn = extern "C" fn(u32) -> u32;
type VFn = extern "C" fn(u32, u32);

struct SpiritProbe {
    watch_obj: u32,
    watch_start: u32,
    hunter_since: u32,
    spawns: u32,
    cfg_path: Option<String>,
    cfg_tried: bool,
    cfg_text: String,
    layers: Vec<u32>,
    last_spawn: u32,
    life: Vec<(u32, u32, u32)>,
    dumped: Vec<u32>,
    sp_idx: u32,
    sp_res: u32,
    slots: Vec<(u32, u32)>,
    sp_loaded: u32,
    sp_last_try: u32,
    arc_res: u32,
    sp_diag: u32,
    pel_idx: u32,
    pel_res: u32,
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

// Layer PEL tersimpan dalam 5 grup: grup g punya jumlah di res+g*20+0x68 dan larik pointer di
// res+g*20+0x74; id layer ada di u16 pada rec+0x50. Fungsi spawn butuh nomor grup yang benar.
fn group_ids(res: u32, g: u32) -> Vec<u32> {
    let mut v: Vec<u32> = Vec::new();
    let b = res + g * 20;
    let cnt = rd32(b + 0x68);
    let arr = rd32(b + 0x74);
    if cnt == 0 || cnt > 512 || !in_heap(arr) {
        return v;
    }
    for i in 0..cnt {
        let rec = rd32(arr + i * 4);
        if !in_heap(rec) {
            continue;
        }
        v.push(rd32(rec + 0x50) & 0xffff);
    }
    v
}

fn in_pool(sl: u32, obj: u32) -> bool {
    for w in 0..5u32 {
        let bits = rd32(sl + POOL_BITS + w * 4);
        for b in 0..32u32 {
            if (bits >> b) & 1 == 0 {
                continue;
            }
            let idx = w * 32 + b;
            if idx < 0x90 && rd32(sl + POOL_ARR + idx * 4) == obj {
                return true;
            }
        }
    }
    false
}

fn dump_obj(f: u32, obj: u32) {
    let mut a = 0u32;
    while a < 0x1c0 {
        error!(
            "[SP] f={} dump +{:#x}: {:08x} {:08x} {:08x} {:08x} {:08x} {:08x} {:08x} {:08x}",
            f,
            a,
            rd32(obj + a),
            rd32(obj + a + 4),
            rd32(obj + a + 8),
            rd32(obj + a + 12),
            rd32(obj + a + 16),
            rd32(obj + a + 20),
            rd32(obj + a + 24),
            rd32(obj + a + 28)
        );
        a += 32;
    }
}

fn spawn_layer(base: u32, entry: u32, hunter: u32, kind: u32, layer: u32) -> u32 {
    let mut p = Params([0u32; 0x100]);
    let pp = p.0.as_mut_ptr();
    let init: ParamFn = unsafe { core::mem::transmute((base + FN_PARAM_INIT) as usize) };
    let drop_fn: ParamFn = unsafe { core::mem::transmute((base + FN_PARAM_DROP) as usize) };
    let owner_info: OwnerFn = unsafe { core::mem::transmute((base + FN_OWNER_INFO) as usize) };
    let spawn: SpawnFn = unsafe { core::mem::transmute((base + FN_SPAWN) as usize) };
    init(pp);
    p.0[2] = kind; // params+8
    unsafe { core::ptr::write((pp as *mut u8).add(0xc), 0u8) };
    p.0[7] |= 2; // params+0x1c
    p.0[0x34] = owner_info(hunter); // params+0xd0
    let obj = spawn(entry, kind, layer, pp, 0);
    if looks_like_object(obj) {
        let vt = rd32(obj);
        let vf: VFn = unsafe { core::mem::transmute(rd32(vt + 0xd4) as usize) };
        vf(obj, 0x10);
    }
    drop_fn(pp);
    obj
}

fn find_group(res: u32, layer: u32) -> Option<u32> {
    for g in 0..5u32 {
        if group_ids(res, g).contains(&layer) {
            return Some(g);
        }
    }
    None
}

fn find_rec(res: u32, layer: u32) -> u32 {
    for g in 0..5u32 {
        let b = res + g * 20;
        let cnt = rd32(b + 0x68);
        let arr = rd32(b + 0x74);
        if cnt == 0 || cnt > 512 || !in_heap(arr) {
            continue;
        }
        for i in 0..cnt {
            let rec = rd32(arr + i * 4);
            if in_heap(rec) && (rd32(rec + 0x50) & 0xffff) == layer {
                return rec;
            }
        }
    }
    0
}

// Cari teks "effect\base\cmNNN_NNN" dalam blok memori (maks len byte) dan catat.
fn scan_base_names(p: u32, len: u32) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let pat = b"effect\\base\\";
    let mut i = 0u32;
    while i + 40 < len && out.len() < 12 {
        let mut ok = true;
        for k in 0..pat.len() {
            if rd8(p + i + k as u32) != pat[k] {
                ok = false;
                break;
            }
        }
        if ok {
            let mut s = String::new();
            for k in 0..40u32 {
                let c = rd8(p + i + k);
                if c < 0x20 || c > 0x7e {
                    break;
                }
                s.push(c as char);
            }
            let short = if s.len() > 12 { String::from(&s[12..]) } else { s.clone() };
            if !out.contains(&short) {
                out.push(short);
            }
            i += 12;
        } else {
            i += 1;
        }
    }
    out
}

// Intip sumber daya EFL yang dimuat game: telusuri pointer sampai 2 tingkat, cari teks "effect\base\...".
fn probe_res(f: u32, layer: u32, tag: &str, res: u32) {
    let mut line = String::new();
    let mut w = 0u32;
    while w < 0x60 {
        line.push_str(&format!("{:08x} ", rd32(res + w)));
        if w % 32 == 28 {
            error!("[SP] f={} L{} {} res+{:#x}: {}", f, layer, tag, w - 28, line);
            line.clear();
        }
        w += 4;
    }
    let mut hits = 0u32;
    let mut x = 0u32;
    while x < 0x80 && hits < 8 {
        let p = rd32(res + x);
        if in_heap(p) && p != res && p + 0x1000 < HEAP_HI {
            let n1 = scan_base_names(p, 0xc00);
            if !n1.is_empty() {
                hits += 1;
                error!("[SP] f={} L{} {} res+{:#x} -> {:#x} bases={:?}", f, layer, tag, x, p, n1);
            } else {
                let mut y = 0u32;
                while y < 0x60 {
                    let q = rd32(p + y);
                    if in_heap(q) && q != p && q != res && q + 0x1000 < HEAP_HI {
                        let n2 = scan_base_names(q, 0xc00);
                        if !n2.is_empty() {
                            hits += 1;
                            error!(
                                "[SP] f={} L{} {} res+{:#x} -> {:#x}+{:#x} -> {:#x} bases={:?}",
                                f, layer, tag, x, p, y, q, n2
                            );
                        }
                    }
                    y += 4;
                }
            }
        }
        x += 4;
    }
    error!("[SP] f={} L{} {} probe done hits={}", f, layer, tag, hits);
}

fn dump_efl(f: u32, res: u32, layer: u32) {
    let rec = find_rec(res, layer);
    if rec == 0 {
        error!("[SP] f={} dump layer {}: record not found", f, layer);
        return;
    }
    let mut w = 0u32;
    while w < 0xb8 {
        let v = rd32(rec + w);
        if in_heap(v) {
            if let Some(name) = read_name(v) {
                if name.starts_with("effect") {
                    error!("[SP] f={} layer {} rec+{:#x} -> res {:#x} name={}", f, layer, w, v, name);
                    probe_res(f, layer, "efl", v);
                }
            }
        }
        w += 4;
    }
}

fn parse_layers(txt: &str) -> Vec<u32> {
    let mut v: Vec<u32> = Vec::new();
    let mut cur: Option<u32> = None;
    for c in txt.chars().chain(core::iter::once(' ')) {
        if let Some(d) = c.to_digit(10) {
            cur = Some(cur.unwrap_or(0).saturating_mul(10).saturating_add(d));
        } else {
            if let Some(n) = cur.take() {
                if n < 4096 && !v.contains(&n) && v.len() < 64 {
                    v.push(n);
                }
            }
        }
    }
    v
}

fn read_cfg(path: &str) -> Option<String> {
    let b = forge::fs::read(path)?;
    let mut s = String::new();
    for &c in b.iter().take(2048) {
        s.push(if c < 0x80 { c as char } else { ' ' });
    }
    Some(s)
}

#[forge::plugin]
impl forge::Plugin for SpiritProbe {
    const NAME: &'static str = "Spirit probe";

    fn new() -> Self {
        error!("[SP] v23 loaded");
        Self {
            watch_obj: 0,
            watch_start: 0,
            hunter_since: 0,
            spawns: 0,
            cfg_path: None,
            cfg_tried: false,
            cfg_text: String::new(),
            layers: Vec::new(),
            last_spawn: 0,
            life: Vec::new(),
            dumped: Vec::new(),
            sp_idx: u32::MAX,
            sp_res: 0,
            slots: vec![(u32::MAX, 0); 12],
            sp_loaded: 0,
            sp_last_try: 0,
            arc_res: 0,
            sp_diag: 0,
            pel_idx: u32::MAX,
            pel_res: 0,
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

        if f % 30 == 0 {
            let p = rd32(self.player_base + 0x1c);
            let h = if looks_like_object(p) && rd32(p) == 0x0194_cf64 { p } else { 0 };
            if h != self.hunter {
                self.hunter = h;
                self.hunter_since = f;
                self.last_spawn = 0;
                // Quest/hunter baru: muat & daftarkan ulang arc kita (tabel efek game dibangun ulang).
                self.sp_res = 0;
                self.slots = vec![(u32::MAX, 0); 12];
                self.arc_res = 0;
                self.sp_loaded = 0;
                self.sp_last_try = 0;
                self.life.clear();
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

        // Baca file konfigurasi (daftar layer) tiap CFG_EVERY frame.
        if f % CFG_EVERY == 0 {
            if self.cfg_path.is_none() && !self.cfg_tried {
                self.cfg_tried = true;
                let mp = forge::fs::romfs::mount_point();
                let c = format!("{}:/nativeNX/plugins/sp_layers.txt", mp);
                let ex = forge::fs::file_exists(&c);
                error!("[SP] cfg try {} exists={}", c, ex);
                if ex {
                    self.cfg_path = Some(c);
                }
                if self.cfg_path.is_none() {
                    error!("[SP] cfg file not found; will retry every 60 s");
                }
            } else if self.cfg_path.is_none() && f % (CFG_EVERY * 30) == 0 {
                self.cfg_tried = false;
            }
            if let Some(p) = self.cfg_path.clone() {
                if let Some(t) = read_cfg(&p) {
                    if t != self.cfg_text {
                        self.cfg_text = t;
                        self.layers = parse_layers(&self.cfg_text);
                        self.last_spawn = 0;
                        error!("[SP] f={} cfg changed, layers={:?}", f, self.layers);
                    }
                }
            }
        }

        if f % PEL_EVERY == 0 {
            let cnt = rd32(sl + PEL_COUNT);
            let arr = rd32(sl + PEL_ARR);
            if cnt > 0 && cnt < 4096 && in_heap(arr) {
                for i in 0..cnt {
                    let res = rd32(arr + i * 4);
                    if !looks_like_object(res) || self.pel_logged.contains(&res) {
                        continue;
                    }
                    if let Some(name) = read_name(res) {
                        if name == "effect\\pel\\pl\\w07_000" {
                            self.pel_idx = i;
                            self.pel_res = res;
                        }
                        if name == "effect\\pel\\pl\\sp_aura_none" && self.sp_res != res {
                            self.sp_idx = i;
                            self.sp_res = res;
                            error!("[SP] f={} sp_aura PEL found idx={} res={:#x}", f, i, res);
                            for g in 0..5u32 {
                                let ids = group_ids(res, g);
                                error!("[SP] sp_aura group {} layers={:?}", g, ids);
                            }
                        }
                        if name.contains("w07") || name.contains("monado") {
                            self.pel_logged.push(res);
                            error!("[SP] f={} pel idx={} res={:#x} name={}", f, i, res, name);
                        }
                    }
                }
            }
        }

        // Muat arc forge milik kita (meniru plugin Monado) satu kali, ulangi maks 3x bila gagal.
        if self.sp_res == 0 && self.hunter != 0 && f - self.hunter_since >= 150 && f % 60 == 0 && self.sp_loaded < 3 && (self.sp_last_try == 0 || f - self.sp_last_try >= 600) {
            let mgr = rd32(base + FN_MGR_PTR);
            if looks_like_object(mgr) {
                self.sp_last_try = f;
                self.sp_loaded += 1;
                let vt = rd32(mgr);
                let fnp = rd32(vt + 0x30);
                let lf: LoadFn = unsafe { core::mem::transmute(fnp as usize) };
                let r = lf(mgr, base + DTI_ARC, ARC_PATH.as_ptr(), 1);
                error!("[SP] f={} load arc/forge/spiritaura mgr={:#x} fn={:#x} -> {:#x}", f, mgr, fnp, r);
                if r != 0 {
                    self.arc_res = r;
                    self.sp_loaded = 99;
                }
            } else if f % 600 == 0 {
                error!("[SP] f={} loader manager not ready ({:#x})", f, mgr);
            }
        }

        // Cari PEL kita di dalam arc yang sudah dimuat, lalu daftarkan ke tabel PEL global.
        if self.arc_res != 0 && self.sp_res == 0 && f % 60 == 30 {
            let ar = self.arc_res;
            let cnt0 = rd32(ar + 0x68);
            let arr = rd32(ar + 0x64);
            let cnt = if cnt0 > 0x80 { 0x80 } else { cnt0 };
            let mut found = [0u32; 12];
            let mut seen_names: Vec<String> = Vec::new();
            let mut nloaded = 0u32;
            let mut nchild = 0u32;
            if in_heap(arr) {
                for i in 0..cnt {
                    let c = rd32(arr + i * 4);
                    if !in_heap(c) {
                        continue;
                    }
                    nchild += 1;
                    let ld = (rd8(c + 0x50) & 0x51) == 1;
                    if ld {
                        nloaded += 1;
                    }
                    if let Some(name) = read_name(c) {
                        if ld {
                            if let Some(rest) = name.strip_prefix("effect\\pel\\pl\\sp_aura") {
                                if let Ok(k) = rest.parse::<usize>() {
                                    if k < 10 {
                                        found[k] = c;
                                    }
                                }
                            } else if let Some(rest) = name.strip_prefix("effect\\pel\\pl\\sp_blue") {
                                if let Ok(k) = rest.parse::<usize>() {
                                    if k < 2 {
                                        found[10 + k] = c;
                                    }
                                }
                            }
                        }
                        if seen_names.len() < 6 {
                            seen_names.push(name);
                        }
                    }
                }
            }
            let nfound = found.iter().filter(|x| **x != 0).count();
            let all_loaded = (nchild >= 50 && nloaded == nchild) || f - self.sp_last_try >= 1800;
            if nfound > 0 && !all_loaded && f % 300 == 30 {
                error!("[SP] f={} waiting: children loaded {}/{} (+0x68={}) pel found {}", f, nloaded, nchild, cnt0, nfound);
            }
            if nfound > 0 && all_loaded {
                let rf: RegFn = unsafe { core::mem::transmute((base + FN_PEL_REGISTER) as usize) };
                for k in 0..12usize {
                    let res = found[k];
                    if res == 0 {
                        continue;
                    }
                    let entry = rf(sl, res);
                    let idx = if in_heap(entry) { rd32(entry + 4) } else { u32::MAX };
                    let ok = idx != u32::MAX && idx < rd32(sl + PEL_COUNT) && rd32(rd32(sl + PEL_ARR) + idx * 4) == res;
                    error!("[SP] f={} register slot {} PEL res={:#x} entry={:#x} idx={} ok={}", f, k, res, entry, idx, ok);
                    if ok {
                        self.slots[k] = (idx, res);
                        if self.sp_res == 0 {
                            self.sp_res = res;
                        }
                        let ids = group_ids(res, 1);
                        error!("[SP] slot {} group1 layers={:?}", k, ids);
                    }
                }
                if self.sp_res == 0 {
                    self.sp_res = 1;
                }
            } else if nfound == 0 && f - self.sp_last_try < 7000 && (f % 600 == 30) {
                error!("[SP] f={} arc {:#x}: children={} (+0x68) arr={:#x} names={:?}", f, ar, cnt0, arr, seen_names);
            }
        }

        // Efek hidup baru (hanya yang BUKAN dari kita; efek buatan kita dicatat terpisah).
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
                    if self.life.iter().any(|e| e.1 == obj) {
                        continue;
                    }
                    lines += 1;
                    error!(
                        "[SP] f={} game effect layer={} pel={:#x} st={}",
                        f,
                        rd32(obj + 0x1b4),
                        rd32(obj + 0x34),
                        rd8(obj + 0x30)
                    );
                }
            }
            self.seen = cur;
        }

        // Umur efek buatan kita: dicek tiap frame, dicatat pada umur tertentu.
        if !self.life.is_empty() {
            let mut keep: Vec<(u32, u32, u32)> = Vec::new();
            for e in self.life.iter() {
                let (layer, obj, start) = *e;
                let age = f - start;
                let vt_ok = looks_like_object(obj) && rd32(obj) == base + EFFECT_VT;
                let st = if vt_ok { rd8(obj + 0x30) } else { 255 };
                let res_ok = vt_ok && (rd32(obj + 0x34) == self.pel_res || self.slots.iter().any(|x| x.1 == rd32(obj + 0x34)));
                let alive = vt_ok && st == 1 && res_ok;
                if !alive {
                    error!("[SP] f={} life layer={} ended after {} frames (vt_ok={} st={} res_ok={})", f, layer, age, vt_ok, st, res_ok);
                } else if age >= LIFE_MAX {
                    error!("[SP] f={} life layer={} STILL ALIVE after {} frames", f, layer, age);
                } else {
                    if age == 1 || age == 5 || age == 30 || age == 90 || age == 180 {
                        error!("[SP] f={} life layer={} alive age={} st={} res={:#x}", f, layer, age, st, rd32(obj + 0x34));
                    }
                    keep.push(*e);
                }
            }
            self.life = keep;
        }

        // Munculkan layer dari file tiap SPAWN_GAP frame. Layer >= 900 berasal dari PEL kita (sp_aura).
        if self.hunter != 0 && !self.layers.is_empty() {
            let t = f - self.hunter_since;
            if t >= SPAWN_FIRST_FRAME && (self.last_spawn == 0 || f - self.last_spawn >= SPAWN_GAP) {
                self.last_spawn = f;
                error!("[SP] f={} SPAWN layers={:?}", f, self.layers);
                let list = self.layers.clone();
                let entries = rd32(sl + 0x64);
                for layer in list {
                    let (pidx, pres) = if layer >= 900 && layer < 912 { self.slots[(layer - 900) as usize] } else { (self.pel_idx, self.pel_res) };
                    if pidx == u32::MAX || pres == 0 {
                        error!("[SP] layer {} skipped: PEL not available yet", layer);
                        continue;
                    }
                    let entry = entries + pidx * 8;
                    if !in_heap(entries) || rd32(entry + 4) != pidx || rd32(rd32(sl + PEL_ARR) + pidx * 4) != pres {
                        error!("[SP] layer {} skipped: entry check failed", layer);
                        continue;
                    }
                    let kind = match find_group(pres, layer) {
                        Some(g) => g,
                        None => {
                            error!("[SP] layer {} not found in PEL", layer);
                            continue;
                        }
                    };
                    let obj = spawn_layer(base, entry, self.hunter, kind, layer);
                    if obj != 0 {
                        if self.life.len() < 96 {
                            self.life.push((layer, obj, f));
                        }
                    } else {
                        error!("[SP] f={} layer {} spawn returned null", f, layer);
                    }
                }
            }
        }

        if f % TICK_EVERY == 0 {
            error!("[SP] tick f={} hunter={:#x} layers={:?}", f, self.hunter, self.layers);
        }
    }
}
