#![no_std]

// Spirit probe: plugin pelacak. Tidak mengubah apa pun di game, hanya mencatat ke log.
// Isi log yang dicari: nama singleton, properti kelas "Player", dan kelas bernama Gauge/Slash/Kiri/Spirit/Soul.
// Catatan: baris log memakai error! supaya tetap tampil walau level log Forge diset "error".

extern crate alloc;

use forge::log::prelude::*;
use forge::mt::object::MtObject;
use forge::singleton::SingletonManager;

const CHECK_EVERY_FRAMES: u32 = 300;
const MAX_DUMPS: u32 = 6;
const KEYWORDS: [&str; 5] = ["gauge", "slash", "kiri", "spirit", "soul"];

struct SpiritProbe {
    frames: u32,
    dumps: u32,
    last_count: usize,
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn dump_properties(obj: &MtObject, class_name: &str) {
    error!("[SP] properties of {}", class_name);
    let props = obj.get_properties();
    for p in props.iter() {
        if !p.has_name() {
            continue;
        }
        error!(
            "[SP]   prop {} type={:?} off=0x{:x} attr=0x{:x}",
            p.name(),
            p.dtype(),
            p.offset(),
            p.attr()
        );
    }
}

fn dump_all(first_dump: bool) -> usize {
    let singletons = SingletonManager::get_all();
    let count = singletons.len();
    error!("[SP] ===== dump start, singletons={} =====", count);

    for (i, obj) in singletons.iter().enumerate() {
        let dti = obj.dti();
        let ptr = &**obj as *const MtObject;
        error!("[SP] #{} {} addr={:p} size=0x{:x}", i, dti.name(), ptr, dti.size());

        if contains_ci(dti.name(), "player") {
            dump_properties(&**obj, dti.name());
        }
    }

    if first_dump {
        if let Some(first) = singletons.first() {
            let mut cur = Some(first.dti());
            let mut walked = 0u32;
            let mut hits = 0u32;
            while let Some(d) = cur {
                if walked > 30000 || hits > 200 {
                    break;
                }
                walked += 1;
                let name = d.name();
                if KEYWORDS.iter().any(|k| contains_ci(name, k)) {
                    hits += 1;
                    error!("[SP] class {} id=0x{:x} size=0x{:x}", name, d.id(), d.size());
                }
                cur = d.link();
            }
            error!("[SP] walked {} classes, matched {}", walked, hits);
        }
    }

    error!("[SP] ===== dump end =====");
    count
}

#[forge::plugin]
impl forge::Plugin for SpiritProbe {
    const NAME: &'static str = "Spirit probe";

    fn new() -> Self {
        error!("[SP] loaded");
        Self {
            frames: 0,
            dumps: 0,
            last_count: 0,
        }
    }

    fn on_update(&mut self, _dt: f32) {
        self.frames = self.frames.saturating_add(1);
        if self.frames % CHECK_EVERY_FRAMES != 0 || self.dumps >= MAX_DUMPS {
            return;
        }

        let count = SingletonManager::get_all().len();
        if count != self.last_count {
            let first = self.dumps == 0;
            self.dumps += 1;
            self.last_count = dump_all(first);
        }
    }
}
