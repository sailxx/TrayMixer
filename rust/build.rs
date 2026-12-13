use std::{fs, path::Path};

fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let project = Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest = project.join("traymixer.manifest");
        let icon = project.join("../TrayMixer.ico");
        let out =
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("traymixer.res");
        fs::write(
            &out,
            icon_resources(&fs::read(&icon).expect("read TrayMixer.ico")),
        )
        .expect("write Windows icon resources");
        println!("cargo:rerun-if-changed={}", icon.display());
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins={}", out.display());
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}

fn icon_resources(icon: &[u8]) -> Vec<u8> {
    let count = u16::from_le_bytes(icon[4..6].try_into().unwrap());
    let mut group = icon[..6].to_vec();
    let mut resources = Vec::new();
    write_resource(&mut resources, 0, 0, &[]);
    for (index, image) in icon[6..6 + 16 * usize::from(count)]
        .as_chunks::<16>()
        .0
        .iter()
        .enumerate()
    {
        let id = (index + 1) as u16;
        let size = u32::from_le_bytes(image[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(image[12..16].try_into().unwrap()) as usize;
        group.extend_from_slice(&image[..12]);
        group.extend(id.to_le_bytes());
        write_resource(&mut resources, 3, id, &icon[offset..offset + size]);
    }
    write_resource(&mut resources, 14, 1, &group);
    write_resource(&mut resources, 16, 1, &version_resource());
    resources
}

fn version_resource() -> Vec<u8> {
    let major = env!("CARGO_PKG_VERSION_MAJOR").parse::<u32>().unwrap();
    let minor = env!("CARGO_PKG_VERSION_MINOR").parse::<u32>().unwrap();
    let patch = env!("CARGO_PKG_VERSION_PATCH").parse::<u32>().unwrap();
    let full = format!("{major}.{minor}.{patch}.0");
    let mut fixed = Vec::new();
    for value in [
        0xfeef04bd,
        0x00010000,
        major << 16 | minor,
        patch << 16,
        major << 16 | minor,
        patch << 16,
        0x3f,
        0,
        0x00040004,
        1,
        0,
        0,
        0,
    ] {
        fixed.extend(value.to_le_bytes());
    }
    let mut strings = Vec::new();
    for (name, value) in [
        ("FileDescription", "TrayMixer"),
        ("ProductName", "TrayMixer"),
        ("CompanyName", "sailxx"),
        ("FileVersion", &full),
        ("ProductVersion", &full),
        ("OriginalFilename", "TrayMixer.exe"),
    ] {
        let bytes: Vec<_> = value
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        strings.extend(version_block(
            name,
            1,
            (bytes.len() / 2) as u16,
            &bytes,
            &[],
        ));
    }
    let table = version_block("040904B0", 1, 0, &[], &strings);
    let mut children = version_block("StringFileInfo", 1, 0, &[], &table);
    let translation = version_block("Translation", 0, 4, &[0x09, 0x04, 0xb0, 0x04], &[]);
    children.extend(version_block("VarFileInfo", 1, 0, &[], &translation));
    version_block("VS_VERSION_INFO", 0, fixed.len() as u16, &fixed, &children)
}

fn version_block(
    key: &str,
    kind: u16,
    value_length: u16,
    value: &[u8],
    children: &[u8],
) -> Vec<u8> {
    let mut block = Vec::new();
    for unit in [0, value_length, kind]
        .into_iter()
        .chain(key.encode_utf16())
        .chain([0])
    {
        block.extend(unit.to_le_bytes());
    }
    block.resize(block.len().next_multiple_of(4), 0);
    block.extend(value);
    block.resize(block.len().next_multiple_of(4), 0);
    block.extend(children);
    let length = block.len() as u16;
    block[..2].copy_from_slice(&length.to_le_bytes());
    block
}

fn write_resource(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32_u32.to_le_bytes());
    for value in [0xffff, kind, 0xffff, id, 0, 0, 0, 0, 0, 0, 0, 0] {
        out.extend(value.to_le_bytes());
    }
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(4), 0);
}
