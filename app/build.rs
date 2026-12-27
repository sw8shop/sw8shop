//! On Windows the icon goes into the executable, where Explorer, the Start menu and the window find it.
//! `icon.ico` holds PNGs of brand/app-icon-small.svg (16 to 32 px) and brand/app-icon.svg (48 to 256 px).

use std::{env, fs, path::PathBuf};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;

fn main() {
    println!("cargo:rerun-if-changed=icon.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = fs::read("icon.ico").unwrap();
    let field = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap()) as usize;
    // A .res file, which the linker takes as it is: the empty resource that starts every one, each size
    // as an icon, then the group that lists them.
    let mut res = resource(0, 0, &[]);
    let mut group = ico[..6].to_vec();
    for i in 0..u16::from_le_bytes([ico[4], ico[5]]) {
        let entry = 6 + 16 * usize::from(i);
        let (size, offset) = (field(entry + 8), field(entry + 12));
        res.extend(resource(RT_ICON, i + 1, &ico[offset..offset + size]));
        group.extend(&ico[entry..entry + 12]);
        group.extend((i + 1).to_le_bytes());
    }
    res.extend(resource(RT_GROUP_ICON, 1, &group));
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("icon.res");
    fs::write(&out, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

fn resource(kind: u16, id: u16, data: &[u8]) -> Vec<u8> {
    let (flags, language) = if kind == 0 { (0u16, 0u16) } else { (0x1010, 0x0409) };
    let mut all = vec![];
    all.extend((data.len() as u32).to_le_bytes());
    all.extend(32u32.to_le_bytes());
    for word in [0xFFFF, kind, 0xFFFF, id, 0, 0, flags, language, 0, 0, 0, 0] {
        all.extend(u16::to_le_bytes(word));
    }
    all.extend(data);
    all.resize(all.len().next_multiple_of(4), 0);
    all
}
