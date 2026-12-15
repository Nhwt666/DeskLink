// Zero-dependency x86_64 Windows COFF (.rsrc$01/.rsrc$02) resource builder.
// Embeds multi-size DeskLink application icon (RT_GROUP_ICON/RT_ICON) and
// VS_VERSION_INFO (FileDescription shown in Windows Task Manager & Explorer).
// Works identically on MSVC link.exe and GNU/LLVM rust-lld without rc.exe/windres.

use std::path::PathBuf;

pub struct AppResource<'a> {
    pub description: &'a str,
    pub product: &'a str,
    pub original_filename: &'a str,
    pub internal_name: &'a str,
    pub version: &'a str,
}

pub fn emit_windows_resources(app: &AppResource<'_>) {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../common/pe_rsrc.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("x86_64") {
        return;
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
    let obj_path = out_dir.join("desklink_rsrc.obj");
    let coff = build_rsrc_coff(app);
    std::fs::write(&obj_path, coff).expect("failed to write desklink_rsrc.obj");
    println!("cargo:rustc-link-arg-bins={}", obj_path.display());
}

fn render_icon_dib(size: u32) -> Vec<u8> {
    let s = size as i32;
    let xor_bytes = (size * size * 4) as usize;
    let mask_stride = (size.div_ceil(32) * 4) as usize;
    let and_bytes = mask_stride * size as usize;

    let mut out = Vec::with_capacity(40 + xor_bytes + and_bytes);
    // BITMAPINFOHEADER (40 bytes); biHeight is 2*size for ICO (XOR + AND masks)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&s.to_le_bytes());
    out.extend_from_slice(&(s * 2).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // 32bpp BGRA
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((xor_bytes + and_bytes) as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);

    // Bottom-up 32bpp BGRA pixels scaled analytically from the 32x32 DeskLink badge design
    let scale = 32.0 / size as f32;
    let half = 15.5f32;
    let rad = 7.0f32;

    for row in (0..s).rev() {
        let fy = (row as f32 + 0.5) * scale - 0.5;
        for col in 0..s {
            let fx = (col as f32 + 0.5) * scale - 0.5;
            let dx = (fx - half).abs() - (14.5 - rad);
            let dy = (fy - half).abs() - (14.5 - rad);
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - rad;
            let cov = (0.5 - dist / scale.min(1.0)).clamp(0.0, 1.0);

            if cov <= 0.0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            let t = ((fx + fy) / 62.0).clamp(0.0, 1.0);
            let mut r = 37.0 + t * (14.0 - 37.0);
            let mut g = 99.0 + t * (165.0 - 99.0);
            let mut b = 235.0 + t * (233.0 - 235.0);

            // Primary monitor frame (top-left) + linked secondary monitor (bottom-right)
            let in_m1_outer = (5.5..=19.5).contains(&fx) && (6.5..=17.5).contains(&fy);
            let in_m1_inner = (7.8..=17.2).contains(&fx) && (8.8..=15.2).contains(&fy);
            let in_m1_stand = (10.5..=14.5).contains(&fx) && (17.5..=19.5).contains(&fy);
            let in_m2_fill = (13.5..=25.5).contains(&fx) && (13.5..=23.5).contains(&fy);
            let in_m2_inner = (15.8..=23.2).contains(&fx) && (15.8..=21.2).contains(&fy);

            if in_m2_fill {
                if in_m2_inner {
                    r = 22.0;
                    g = 40.0;
                    b = 76.0;
                } else {
                    r = 248.0;
                    g = 250.0;
                    b = 252.0;
                }
            } else if (in_m1_outer && !in_m1_inner) || in_m1_stand {
                r = 226.0;
                g = 240.0;
                b = 255.0;
            }

            let a = (cov * 255.0).round() as u8;
            out.push(b.round() as u8);
            out.push(g.round() as u8);
            out.push(r.round() as u8);
            out.push(a);
        }
    }

    // 1bpp AND mask (alpha channel handles transparency on XP+; mark fully transparent bits = 1)
    let mut mask = vec![0u8; and_bytes];
    for row in 0..size as usize {
        for col in 0..size as usize {
            let alpha = out[40 + (row * size as usize + col) * 4 + 3];
            if alpha == 0 {
                mask[row * mask_stride + (col / 8)] |= 0x80 >> (col % 8);
            }
        }
    }
    out.extend_from_slice(&mask);
    out
}

fn build_group_icon(sizes_and_lens: &[(u32, usize)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + sizes_and_lens.len() * 14);
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    out.extend_from_slice(&(sizes_and_lens.len() as u16).to_le_bytes());
    for (idx, &(sz, len)) in sizes_and_lens.iter().enumerate() {
        let dim = if sz >= 256 { 0u8 } else { sz as u8 };
        out.push(dim);
        out.push(dim);
        out.push(0); // color count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bit count
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&((idx + 1) as u16).to_le_bytes()); // RT_ICON id
    }
    out
}

fn push_utf16_nul(buf: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16() {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
}

fn pad_align(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() & (align - 1);
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

fn pad4(buf: &mut Vec<u8>) {
    pad_align(buf, 4);
}

fn build_ver_block(
    key: &str,
    w_type: u16,
    value_bytes: &[u8],
    value_len_field: u16,
    children: &[Vec<u8>],
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    buf.extend_from_slice(&value_len_field.to_le_bytes());
    buf.extend_from_slice(&w_type.to_le_bytes());
    push_utf16_nul(&mut buf, key);
    if !value_bytes.is_empty() || !children.is_empty() {
        pad4(&mut buf);
    }
    buf.extend_from_slice(value_bytes);
    for (i, ch) in children.iter().enumerate() {
        pad4(&mut buf);
        buf.extend_from_slice(ch);
        if i + 1 < children.len() {
            pad4(&mut buf);
        }
    }
    let total = buf.len() as u16;
    buf[0..2].copy_from_slice(&total.to_le_bytes());
    buf
}

fn parse_version_quad(ver: &str) -> [u16; 4] {
    let mut parts = [0u16; 4];
    for (i, p) in ver.split('.').take(4).enumerate() {
        parts[i] = p.parse::<u16>().unwrap_or(0);
    }
    parts
}

fn build_version_info(app: &AppResource<'_>) -> Vec<u8> {
    let v = parse_version_quad(app.version);
    let ver_ms = ((v[0] as u32) << 16) | (v[1] as u32);
    let ver_ls = ((v[2] as u32) << 16) | (v[3] as u32);
    let file_ver_str = format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3]);

    // VS_FIXEDFILEINFO (52 bytes)
    let mut fixed = Vec::with_capacity(52);
    for word in [
        0xFEEF_04BDu32, // dwSignature
        0x0001_0000,    // dwStrucVersion
        ver_ms,         // dwFileVersionMS
        ver_ls,         // dwFileVersionLS
        ver_ms,         // dwProductVersionMS
        ver_ls,         // dwProductVersionLS
        0x0000_003F,    // dwFileFlagsMask
        0x0000_0000,    // dwFileFlags
        0x0004_0004,    // dwFileOS = VOS_NT_WINDOWS32
        0x0000_0001,    // dwFileType = VFT_APP
        0x0000_0000,    // dwFileSubtype
        0x0000_0000,    // dwFileDateMS
        0x0000_0000,    // dwFileDateLS
    ] {
        fixed.extend_from_slice(&word.to_le_bytes());
    }

    let entries = [
        ("CompanyName", app.product),
        ("FileDescription", app.description),
        ("FileVersion", file_ver_str.as_str()),
        ("InternalName", app.internal_name),
        ("LegalCopyright", "MIT License"),
        ("OriginalFilename", app.original_filename),
        ("ProductName", app.product),
        ("ProductVersion", app.version),
    ];

    let string_blocks: Vec<Vec<u8>> = entries
        .iter()
        .map(|&(k, val)| {
            let mut vb = Vec::new();
            push_utf16_nul(&mut vb, val);
            let w_val_len = (vb.len() / 2) as u16; // WORDs for text String blocks
            build_ver_block(k, 1, &vb, w_val_len, &[])
        })
        .collect();

    let str_table = build_ver_block("040904B0", 1, &[], 0, &string_blocks);
    let str_file_info = build_ver_block("StringFileInfo", 1, &[], 0, &[str_table]);

    let mut trans_val = Vec::with_capacity(4);
    trans_val.extend_from_slice(&0x0409u16.to_le_bytes()); // US English
    trans_val.extend_from_slice(&0x04B0u16.to_le_bytes()); // UTF-16 Unicode
    let var_block = build_ver_block("Translation", 0, &trans_val, 4, &[]);
    let var_file_info = build_ver_block("VarFileInfo", 1, &[], 0, &[var_block]);

    build_ver_block(
        "VS_VERSION_INFO",
        0,
        &fixed,
        fixed.len() as u16,
        &[str_file_info, var_file_info],
    )
}

struct RsrcLeaf {
    res_type: u32,
    res_id: u32,
    lang_id: u32,
    data: Vec<u8>,
}

fn write_dir_header(buf: &mut Vec<u8>, id_count: u16) {
    buf.extend_from_slice(&[0u8; 14]);
    buf.extend_from_slice(&id_count.to_le_bytes());
}

pub fn build_rsrc_coff(app: &AppResource<'_>) -> Vec<u8> {
    let icon_sizes = [16u32, 32, 48, 64];
    let icon_dibs: Vec<(u32, Vec<u8>)> = icon_sizes.iter().map(|&sz| (sz, render_icon_dib(sz))).collect();
    let group_meta: Vec<(u32, usize)> = icon_dibs.iter().map(|(sz, b)| (*sz, b.len())).collect();
    let group_icon = build_group_icon(&group_meta);
    let version_info = build_version_info(app);

    // Must be sorted by (res_type, res_id, lang_id) ascending for PE binary search
    let mut leaves: Vec<RsrcLeaf> = Vec::new();
    for (idx, (_, dib)) in icon_dibs.into_iter().enumerate() {
        leaves.push(RsrcLeaf { res_type: 3, res_id: (idx + 1) as u32, lang_id: 0x0409, data: dib });
    }
    leaves.push(RsrcLeaf { res_type: 14, res_id: 1, lang_id: 0x0409, data: group_icon });
    leaves.push(RsrcLeaf { res_type: 16, res_id: 1, lang_id: 0x0409, data: version_info });

    // Group leaves into Type -> ID -> Lang hierarchy
    type IdGroup = (u32, Vec<usize>);
    let mut types: Vec<(u32, Vec<IdGroup>)> = Vec::new();
    for (leaf_idx, leaf) in leaves.iter().enumerate() {
        if let Some(t) = types.iter_mut().find(|(rt, _)| *rt == leaf.res_type) {
            if let Some(id_grp) = t.1.iter_mut().find(|(id, _)| *id == leaf.res_id) {
                id_grp.1.push(leaf_idx);
            } else {
                t.1.push((leaf.res_id, vec![leaf_idx]));
            }
        } else {
            types.push((leaf.res_type, vec![(leaf.res_id, vec![leaf_idx])]));
        }
    }

    // Layout .rsrc$01: [root dir][type dirs...][lang dirs...][data entries...]
    let root_size = 16 + types.len() * 8;
    let mut type_dir_offsets = Vec::with_capacity(types.len());
    let mut cursor = root_size;
    for (_, ids) in &types {
        type_dir_offsets.push(cursor);
        cursor += 16 + ids.len() * 8;
    }
    let mut lang_dir_offsets = Vec::new();
    for (_, ids) in &types {
        for (_, langs) in ids {
            lang_dir_offsets.push(cursor);
            cursor += 16 + langs.len() * 8;
        }
    }
    let data_entries_start = cursor;

    let mut rsrc01 = Vec::with_capacity(data_entries_start + leaves.len() * 16);
    // Root directory (Level 1: Types)
    write_dir_header(&mut rsrc01, types.len() as u16);
    for (ti, (res_type, _)) in types.iter().enumerate() {
        rsrc01.extend_from_slice(&res_type.to_le_bytes());
        rsrc01.extend_from_slice(&(0x8000_0000u32 | type_dir_offsets[ti] as u32).to_le_bytes());
    }
    // Level 2: Resource IDs per Type
    let mut lang_cursor = 0usize;
    for (_, ids) in &types {
        write_dir_header(&mut rsrc01, ids.len() as u16);
        for (res_id, _) in ids {
            rsrc01.extend_from_slice(&res_id.to_le_bytes());
            rsrc01.extend_from_slice(&(0x8000_0000u32 | lang_dir_offsets[lang_cursor] as u32).to_le_bytes());
            lang_cursor += 1;
        }
    }
    // Level 3: Language IDs -> IMAGE_RESOURCE_DATA_ENTRY
    let mut leaf_order = Vec::with_capacity(leaves.len());
    for (_, ids) in &types {
        for (_, langs) in ids {
            write_dir_header(&mut rsrc01, langs.len() as u16);
            for &leaf_idx in langs {
                let entry_off = data_entries_start + leaf_order.len() * 16;
                rsrc01.extend_from_slice(&leaves[leaf_idx].lang_id.to_le_bytes());
                rsrc01.extend_from_slice(&(entry_off as u32).to_le_bytes());
                leaf_order.push(leaf_idx);
            }
        }
    }

    // Level 4: IMAGE_RESOURCE_DATA_ENTRY array + .rsrc$02 payload + relocations + symbols
    let mut rsrc02 = Vec::new();
    let mut relocs = Vec::with_capacity(leaf_order.len() * 10);
    let mut symbols = Vec::with_capacity(leaf_order.len() * 18);

    for (sym_idx, &leaf_idx) in leaf_order.iter().enumerate() {
        let entry_off = rsrc01.len() as u32;
        let data_off = rsrc02.len() as u32;
        let data = &leaves[leaf_idx].data;
        rsrc02.extend_from_slice(data);
        pad_align(&mut rsrc02, 8);

        // IMAGE_RESOURCE_DATA_ENTRY: OffsetToData=0 (relocated), Size, CodePage=0, Reserved=0
        rsrc01.extend_from_slice(&0u32.to_le_bytes());
        rsrc01.extend_from_slice(&(data.len() as u32).to_le_bytes());
        rsrc01.extend_from_slice(&0u32.to_le_bytes());
        rsrc01.extend_from_slice(&0u32.to_le_bytes());

        // Relocation: IMAGE_REL_AMD64_ADDR32NB (3) at OffsetToData -> symbol sym_idx
        relocs.extend_from_slice(&entry_off.to_le_bytes());
        relocs.extend_from_slice(&(sym_idx as u32).to_le_bytes());
        relocs.extend_from_slice(&3u16.to_le_bytes());

        // COFF Symbol (18 bytes): static symbol "$R000000" in section 2 (.rsrc$02)
        let name = format!("$R{sym_idx:06X}");
        let mut name_bytes = [0u8; 8];
        name_bytes.copy_from_slice(&name.as_bytes()[..8]);
        symbols.extend_from_slice(&name_bytes);
        symbols.extend_from_slice(&data_off.to_le_bytes());
        symbols.extend_from_slice(&2i16.to_le_bytes()); // Section 2 (.rsrc$02)
        symbols.extend_from_slice(&0u16.to_le_bytes()); // Type
        symbols.push(3); // IMAGE_SYM_CLASS_STATIC
        symbols.push(0); // NumberOfAuxSymbols
    }

    // Assemble final x86_64 COFF object:
    // [20B COFF header][40B .rsrc$01 hdr][40B .rsrc$02 hdr][rsrc01][relocs][rsrc02][symbols][4B strtab]
    let hdr_end = 20u32 + 2 * 40;
    let rsrc01_off = hdr_end;
    let relocs_off = rsrc01_off + rsrc01.len() as u32;
    let rsrc02_off = relocs_off + relocs.len() as u32;
    let symtab_off = rsrc02_off + rsrc02.len() as u32;
    let num_syms = leaf_order.len() as u32;

    let mut coff = Vec::with_capacity(symtab_off as usize + symbols.len() + 4);
    // COFF File Header (20 bytes)
    coff.extend_from_slice(&0x8664u16.to_le_bytes()); // IMAGE_FILE_MACHINE_AMD64
    coff.extend_from_slice(&2u16.to_le_bytes());      // NumberOfSections
    coff.extend_from_slice(&0u32.to_le_bytes());      // TimeDateStamp
    coff.extend_from_slice(&symtab_off.to_le_bytes());
    coff.extend_from_slice(&num_syms.to_le_bytes());
    coff.extend_from_slice(&0u16.to_le_bytes());      // SizeOfOptionalHeader
    coff.extend_from_slice(&0u16.to_le_bytes());      // Characteristics

    // Section 1 Header: .rsrc$01
    coff.extend_from_slice(b".rsrc$01");
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    coff.extend_from_slice(&(rsrc01.len() as u32).to_le_bytes());
    coff.extend_from_slice(&rsrc01_off.to_le_bytes());
    coff.extend_from_slice(&relocs_off.to_le_bytes());
    coff.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    coff.extend_from_slice(&(leaf_order.len() as u16).to_le_bytes());
    coff.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    coff.extend_from_slice(&0x4000_0040u32.to_le_bytes()); // CNT_INITIALIZED_DATA | MEM_READ

    // Section 2 Header: .rsrc$02
    coff.extend_from_slice(b".rsrc$02");
    coff.extend_from_slice(&0u32.to_le_bytes());
    coff.extend_from_slice(&0u32.to_le_bytes());
    coff.extend_from_slice(&(rsrc02.len() as u32).to_le_bytes());
    coff.extend_from_slice(&rsrc02_off.to_le_bytes());
    coff.extend_from_slice(&0u32.to_le_bytes());
    coff.extend_from_slice(&0u32.to_le_bytes());
    coff.extend_from_slice(&0u16.to_le_bytes());
    coff.extend_from_slice(&0u16.to_le_bytes());
    coff.extend_from_slice(&0x4000_0040u32.to_le_bytes());

    coff.extend_from_slice(&rsrc01);
    coff.extend_from_slice(&relocs);
    coff.extend_from_slice(&rsrc02);
    coff.extend_from_slice(&symbols);
    coff.extend_from_slice(&4u32.to_le_bytes()); // Empty COFF string table (size = 4)
    coff
}
