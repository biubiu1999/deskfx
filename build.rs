//! 构建脚本：将 `assets/app_icon.ico` 多分辨率应用图标
//! 连同 Common-Controls v6 / Per-Monitor DPI v2 清单一起打包为标准 Win32 `.res` 链接进可执行文件。

use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_MANIFEST: u16 = 24;

const MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="*" name="DeskFX" type="win32"/>
  <description>DeskFX Desktop Customization</description>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"/>
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2,PerMonitor</dpiAwareness>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn read_u16(data: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([data[off], data[off + 1]])
}

fn read_u32(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn push_resource(buf: &mut Vec<u8>, res_type: u16, res_id: u16, data: &[u8]) {
    pad4(buf);
    push_u32(buf, data.len() as u32);
    push_u32(buf, 32); // HeaderSize: 32 bytes
    push_u16(buf, 0xFFFF);
    push_u16(buf, res_type);
    push_u16(buf, 0xFFFF);
    push_u16(buf, res_id);
    push_u32(buf, 0); // DataVersion
    push_u16(buf, 0x1030); // MOVEABLE | PURE | DISCARDABLE
    push_u16(buf, 0x0409); // en-US
    push_u32(buf, 0); // Version
    push_u32(buf, 0); // Characteristics
    buf.extend_from_slice(data);
    pad4(buf);
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/app_icon.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("assets").join("app_icon.ico");
    let ico = fs::read(&ico_path).expect("failed to read assets/app_icon.ico");
    assert!(
        ico.len() >= 6 && read_u16(&ico, 0) == 0 && read_u16(&ico, 2) == 1,
        "invalid ICO header in assets/app_icon.ico"
    );
    let count = read_u16(&ico, 4) as usize;
    assert!(
        count > 0 && ico.len() >= 6 + count * 16,
        "truncated ICO directory in assets/app_icon.ico"
    );

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let mut res = Vec::with_capacity(ico.len() + 4096);

    // 32 字节标准空资源文件头
    push_u32(&mut res, 0);
    push_u32(&mut res, 32);
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 0);
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 0);
    push_u32(&mut res, 0);
    push_u16(&mut res, 0);
    push_u16(&mut res, 0);
    push_u32(&mut res, 0);
    push_u32(&mut res, 0);

    // 1. 嵌入 assets/app_icon.ico 中的全部分辨率图标（RT_ICON + RT_GROUP_ICON #1）
    let mut group = Vec::with_capacity(6 + count * 14);
    push_u16(&mut group, 0); // idReserved
    push_u16(&mut group, 1); // idType = ICON
    push_u16(&mut group, count as u16);

    for i in 0..count {
        let dir_off = 6 + i * 16;
        let width = ico[dir_off];
        let height = ico[dir_off + 1];
        let color_count = ico[dir_off + 2];
        let reserved = ico[dir_off + 3];
        let planes = read_u16(&ico, dir_off + 4);
        let bit_count = read_u16(&ico, dir_off + 6);
        let bytes_in_res = read_u32(&ico, dir_off + 8) as usize;
        let img_offset = read_u32(&ico, dir_off + 12) as usize;
        let payload = &ico[img_offset..img_offset + bytes_in_res];

        let icon_id = (i + 1) as u16;
        push_resource(&mut res, RT_ICON, icon_id, payload);

        group.push(width);
        group.push(height);
        group.push(color_count);
        group.push(reserved);
        push_u16(&mut group, if planes == 0 { 1 } else { planes });
        push_u16(&mut group, if bit_count == 0 { 32 } else { bit_count });
        push_u32(&mut group, bytes_in_res as u32);
        push_u16(&mut group, icon_id);
    }
    push_resource(&mut res, RT_GROUP_ICON, 1, &group);

    // 2. 嵌入 Common-Controls v6 + Per-Monitor DPI v2 清单（RT_MANIFEST #1）
    push_resource(&mut res, RT_MANIFEST, 1, MANIFEST_XML.as_bytes());

    let res_path = out_dir.join("deskfx.res");
    fs::write(&res_path, &res).expect("failed to write deskfx.res");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}
