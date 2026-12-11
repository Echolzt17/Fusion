//! Only explicitly inspected, publisher-signed engine pairs are supported.
//! Unknown upgrades fail closed until the isolated profile/pipe probe is repeated.
use pool_core::Result;
use sha2::{Digest, Sha256};
use std::{io::Read, path::PathBuf};

#[cfg(windows)]
fn icon_path() -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let key = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Doubao\0"
        .encode_utf16()
        .collect::<Vec<_>>();
    let name = "DisplayIcon\0".encode_utf16().collect::<Vec<_>>();
    let mut bytes = 0;
    if unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    } != 0
        || bytes > 65536
    {
        return None;
    }
    let mut data = vec![0u16; (bytes as usize).div_ceil(2)];
    if unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    } != 0
    {
        return None;
    }
    String::from_utf16(&data[..data.iter().position(|c| *c == 0).unwrap_or(data.len())]).ok()
}
fn digest(path: &std::path::Path) -> Result<String> {
    let mut f = std::fs::File::open(path).map_err(|_| "无法读取豆包安装文件")?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buffer).map_err(|_| "无法核验豆包安装文件")?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub fn discover() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let icon = icon_path().ok_or("未找到当前 Windows 用户安装的官方豆包")?;
        let root = PathBuf::from(icon.trim_matches('"'))
            .parent()
            .ok_or("豆包安装位置无效")?
            .to_path_buf();
        let exe = root.join("app/Doubao.exe");
        let dll = root.join("app/Doubao.dll");
        if !exe.is_absolute() {
            return Err("豆包安装位置无效".into());
        }
        let engine = digest(&exe)?;
        let library = digest(&dll)?;
        if !matches!(
            (engine.as_str(), library.as_str()),
            (
                "b79f4e605f3dabf817a388c39644adda387fb8757f77355e90380d32aab41a78",
                "5d3dee583c16e446e0a0c0bfd668f14053664d3dcc35b2d377b2380dbfbb06aa"
            ) | (
                "4187fd8d144b0a671720ad594c62eac6efb4241e80fee07cf14e6236b18b0dcb",
                "9375c07bcd4e1d0aaceae3f3ba28e873e6272b1518eb2013d6309d95a6f6fbb9"
            )
        ) {
            return Err("此豆包版本尚未验证独立目录与管道能力，未启动或修改原客户端".into());
        }
        return Ok(exe);
    }
    #[cfg(not(windows))]
    Err("豆包原生接入仅支持 Windows".into())
}
