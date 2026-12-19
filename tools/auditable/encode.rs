//! Turns the crate list of `defs.bzl` (JSON) into an assembler file with the
//! cargo-auditable section: the JSON in a zlib stream.
//!
//! Usage: encode <list.json> <out.S>. The zlib blocks are "stored" (not
//! compressed), so this needs no dependency, the output never changes with a
//! compressor version, and tools/release/verify-archive.sh can grep it.

use std::{env, fmt::Write as _, fs, process::exit};

fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let blocks = data.chunks(0xffff).count();
    for (i, block) in data.chunks(0xffff).enumerate() {
        out.push(u8::from(i + 1 == blocks));
        let len = block.len() as u16;
        out.extend(len.to_le_bytes());
        out.extend((!len).to_le_bytes());
        out.extend(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend((b << 16 | a).to_be_bytes());
    out
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let [_, listing, out] = args.as_slice() else {
        eprintln!("usage: encode <list.json> <out.S>");
        exit(2);
    };
    let data = zlib_stored(&fs::read(listing).unwrap());
    let mut asm = String::from(
        "#if defined(__APPLE__)\n\
         .section __DATA,.dep-v0\n\
         #define SYM _AUDITABLE_VERSION_INFO\n\
         #else\n\
         .section .dep-v0,\"a\"\n\
         #define SYM AUDITABLE_VERSION_INFO\n\
         #endif\n\
         .globl SYM\n\
         SYM:\n",
    );
    for row in data.chunks(32) {
        let bytes: Vec<String> = row.iter().map(u8::to_string).collect();
        writeln!(asm, ".byte {}", bytes.join(",")).unwrap();
    }
    asm.push_str("#if defined(__ELF__)\n.section .note.GNU-stack,\"\"\n#endif\n");
    fs::write(out, asm).unwrap();
}
