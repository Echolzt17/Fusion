use super::{
    model::{id, Video},
    Result,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File, Metadata},
    io::Read,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "m4v", "mxf", "mkv", "webm", "avi", "wmv", "mts", "m2ts", "mpg", "mpeg", "flv",
    "3gp", "ts",
];

pub fn is_video(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
        VIDEO_EXTENSIONS
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
    })
}

pub fn path_key(path: &Path) -> String {
    let path = path.to_string_lossy().replace('/', "\\");
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}").to_lowercase()
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_lowercase()
    }
}

pub fn under(path: &Path, root: &Path) -> bool {
    let path = path_key(path);
    let root = path_key(root);
    path == root
        || path
            .strip_prefix(root.trim_end_matches('\\'))
            .is_some_and(|part| part.starts_with('\\'))
}

pub fn volume_label(path: &Path) -> String {
    use std::path::Component;
    match path.components().next() {
        Some(Component::Prefix(prefix)) => format!("{}\\", prefix.as_os_str().to_string_lossy()),
        _ => String::new(),
    }
}

pub fn valid_absolute(path: &Path) -> bool {
    use std::path::Component;
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
}

pub fn checked_path(path: &Path, is_dir: bool) -> Result<Metadata> {
    if !valid_absolute(path) {
        return Err("请选择有效的本机路径".into());
    }
    let mut final_metadata = None;
    // Validate each ancestor before asking the filesystem about any child.
    // Even inspecting the leaf first can follow an intermediate junction.
    let parents: Vec<_> = path
        .ancestors()
        .take_while(|parent| parent.has_root())
        .collect();
    for component in parents.into_iter().rev() {
        let metadata =
            fs::symlink_metadata(component).map_err(|_| "路径不可访问，请检查文件或磁盘连接")?;
        if unsafe_entry(&metadata) {
            return Err("路径包含链接或尚未下载的文件".into());
        }
        final_metadata = Some(metadata);
    }
    let metadata = final_metadata.ok_or("路径不可访问")?;
    if (is_dir && !metadata.is_dir()) || (!is_dir && !metadata.is_file()) {
        return Err("选中的路径类型不正确".into());
    }
    Ok(metadata)
}

pub fn unsafe_entry(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reparse point, offline, recall on open, recall on data access.
        metadata.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x400000) != 0
    }
    #[cfg(not(windows))]
    false
}

pub fn stamp(modified: SystemTime) -> u64 {
    modified
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

pub fn video_metadata(video: &Video) -> Result<Metadata> {
    let metadata = checked_path(&video.path, false)?;
    if metadata.len() != video.size
        || metadata.modified().ok().map(stamp).unwrap_or(0) != video.modified
    {
        return Err(format!("「{}」已变化，请重新添加该样片", video.name));
    }
    Ok(metadata)
}

pub fn read_video(path: PathBuf) -> Result<Video> {
    read_video_while(path, || true)
}

pub(super) fn read_video_while(path: PathBuf, active: impl Fn() -> bool) -> Result<Video> {
    if !is_video(&path) {
        return Err("请选择支持的视频文件".into());
    }
    let metadata = checked_path(&path, false)?;
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or("无法读取样片名称")?
        .to_owned();
    let mut file = File::open(&path).map_err(|_| format!("无法读取样片「{name}」"))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut total = 0;
    loop {
        if !active() {
            return Err("检查已暂停".into());
        }
        let count = file
            .read(&mut buffer)
            .map_err(|_| format!("读取样片「{name}」时失败"))?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        total += count as u64;
    }
    let (duration_seconds, width, height) = media(&path);
    let video = Video {
        id: id(),
        path,
        name,
        size: metadata.len(),
        modified: metadata.modified().ok().map(stamp).unwrap_or(0),
        hash: format!("{:x}", hash.finalize()),
        duration_seconds,
        width,
        height,
    };
    if total != video.size {
        return Err("样片在读取时发生变化，请重新添加".into());
    }
    video_metadata(&video)?;
    Ok(video)
}

#[cfg(windows)]
mod windows_support {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::{
        ffi::OsString,
        mem::size_of,
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
            io::AsRawHandle,
        },
    };
    use windows::{
        core::{w, PCWSTR},
        Win32::{
            Foundation::{HANDLE, HWND, PROPERTYKEY, SIZE},
            Graphics::Gdi::{
                CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP,
                BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
            },
            Storage::FileSystem::{
                GetDriveTypeW, GetFileInformationByHandle, GetLogicalDrives,
                BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT,
            },
            System::{
                Com::{
                    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
                    StructuredStorage::{PropVariantClear, PropVariantToUInt64},
                    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
                },
                Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    THREAD_PRIORITY_NORMAL,
                },
            },
            UI::Shell::{
                Common::COMDLG_FILTERSPEC,
                FileOpenDialog, IFileOpenDialog, IShellItemImageFactory,
                PropertiesSystem::{
                    IPropertyStore, PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
                    GPS_DEFAULT,
                },
                SHCreateItemFromParsingName, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
                FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
                SIGDN_FILESYSPATH, SIIGBF_THUMBNAILONLY,
            },
        },
    };

    fn wide(path: &OsStr) -> Vec<u16> {
        path.encode_wide().chain(Some(0)).collect()
    }

    struct Apartment;
    impl Apartment {
        fn enter(sta: bool) -> windows::core::Result<Self> {
            unsafe {
                CoInitializeEx(
                    None,
                    if sta {
                        COINIT_APARTMENTTHREADED
                    } else {
                        COINIT_MULTITHREADED
                    },
                )
                .ok()?;
            }
            Ok(Self)
        }
    }
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }

    pub fn roots() -> Vec<PathBuf> {
        let drives = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter_map(|index| {
                if drives & (1 << index) == 0 {
                    return None;
                }
                let root = PathBuf::from(format!("{}:\\", char::from(b'A' + index)));
                is_local_volume(&root).then_some(root)
            })
            .collect()
    }

    pub fn is_local_volume(path: &Path) -> bool {
        use std::path::{Component, Prefix};
        let letter = match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
                _ => return false,
            },
            _ => return false,
        };
        let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // DRIVE_REMOVABLE and DRIVE_FIXED. A mapped drive also has a letter.
        matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3)
    }

    pub fn identity(path: &Path) -> Option<String> {
        let file = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe {
            GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info).ok()?;
        }
        if info.nFileIndexHigh == 0 && info.nFileIndexLow == 0 {
            return None;
        }
        Some(format!(
            "file:{}:{}:{}",
            info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
        ))
    }

    pub struct LowPriority;
    impl LowPriority {
        pub fn new() -> Self {
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            Self
        }
    }
    impl Drop for LowPriority {
        fn drop(&mut self) {
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL) };
        }
    }

    pub fn pick_inner(kind: &str, owner: isize) -> windows::core::Result<Vec<PathBuf>> {
        let _apartment = Apartment::enter(true)?;
        unsafe {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let mut options =
                dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR;
            let label = match kind {
                "scan" => w!("选择项目扫描范围"),
                "outputs" => w!("选择剪辑软件的公共导出目录"),
                "destination" => w!("选择月报与样片保存位置"),
                "project" => w!("选择项目文件夹"),
                _ => w!("选择样片"),
            };
            if kind != "video" {
                options |= FOS_PICKFOLDERS;
            } else {
                options |= FOS_FILEMUSTEXIST;
                let spec = wide(OsStr::new(
                    &VIDEO_EXTENSIONS
                        .iter()
                        .map(|ext| format!("*.{ext}"))
                        .collect::<Vec<_>>()
                        .join(";"),
                ));
                dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
                    pszName: w!("视频文件"),
                    pszSpec: PCWSTR(spec.as_ptr()),
                }])?;
            }
            if matches!(kind, "scan" | "outputs" | "video") {
                options |= FOS_ALLOWMULTISELECT;
            }
            dialog.SetOptions(options)?;
            dialog.SetTitle(label)?;
            if let Err(error) = dialog.Show(Some(HWND(owner as *mut _))) {
                if error.code().0 as u32 == 0x800704C7 {
                    return Ok(Vec::new());
                }
                return Err(error);
            }
            let selected = dialog.GetResults()?;
            let mut paths = Vec::new();
            for index in 0..selected.GetCount()? {
                let value = selected
                    .GetItemAt(index)?
                    .GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = OsString::from_wide(value.as_wide());
                CoTaskMemFree(Some(value.0.cast()));
                paths.push(PathBuf::from(path));
            }
            Ok(paths)
        }
    }

    fn properties(path: &Path) -> windows::core::Result<(Option<u32>, Option<u32>, Option<u32>)> {
        let _apartment = Apartment::enter(false)?;
        let path = wide(path.as_os_str());
        unsafe {
            let store: IPropertyStore =
                SHGetPropertyStoreFromParsingName(PCWSTR(path.as_ptr()), None, GPS_DEFAULT)?;
            let property = |name: PCWSTR| -> Option<u64> {
                let mut key = PROPERTYKEY::default();
                PSGetPropertyKeyFromName(name, &mut key).ok()?;
                let mut value = store.GetValue(&key).ok()?;
                let result = PropVariantToUInt64(&value).ok();
                let _ = PropVariantClear(&mut value);
                result
            };
            let positive = |name| property(name).filter(|value| *value > 0);
            let duration = positive(w!("System.Media.Duration"))
                .and_then(|value| u32::try_from(value.saturating_add(5_000_000) / 10_000_000).ok());
            let width = positive(w!("System.Video.FrameWidth")).and_then(|v| u32::try_from(v).ok());
            let height =
                positive(w!("System.Video.FrameHeight")).and_then(|v| u32::try_from(v).ok());
            Ok((duration, width, height))
        }
    }

    pub fn media(path: &Path) -> (Option<u32>, Option<u32>, Option<u32>) {
        properties(path).unwrap_or_default()
    }

    pub fn thumbnail(path: &Path) -> Option<String> {
        let _apartment = Apartment::enter(false).ok()?;
        let wide_path = wide(path.as_os_str());
        unsafe {
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None).ok()?;
            let bitmap = factory
                .GetImage(SIZE { cx: 320, cy: 186 }, SIIGBF_THUMBNAILONLY)
                .ok()?;
            let result = (|| {
                let mut shape = BITMAP::default();
                if GetObjectW(
                    bitmap.into(),
                    size_of::<BITMAP>() as i32,
                    Some((&mut shape as *mut BITMAP).cast()),
                ) == 0
                    || !(1..=320).contains(&shape.bmWidth)
                    || !(1..=186).contains(&shape.bmHeight)
                {
                    return None;
                }
                let mut info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: shape.bmWidth,
                        biHeight: shape.bmHeight,
                        biPlanes: 1,
                        biBitCount: 24,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let size = ((shape.bmWidth as usize * 3 + 3) & !3) * shape.bmHeight as usize;
                let mut bmp = vec![0; 54 + size];
                bmp[..2].copy_from_slice(b"BM");
                bmp[2..6].copy_from_slice(&((54 + size) as u32).to_le_bytes());
                bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
                bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
                bmp[18..22].copy_from_slice(&shape.bmWidth.to_le_bytes());
                bmp[22..26].copy_from_slice(&shape.bmHeight.to_le_bytes());
                bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
                bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
                let dc = CreateCompatibleDC(None);
                if dc.is_invalid() {
                    return None;
                }
                let read = GetDIBits(
                    dc,
                    bitmap,
                    0,
                    shape.bmHeight as u32,
                    Some(bmp[54..].as_mut_ptr().cast()),
                    &mut info,
                    DIB_RGB_COLORS,
                );
                let _ = DeleteDC(dc);
                (read == shape.bmHeight)
                    .then(|| format!("data:image/bmp;base64,{}", STANDARD.encode(bmp)))
            })();
            let _ = DeleteObject(bitmap.into());
            result
        }
    }
}

#[cfg(windows)]
pub use windows_support::{identity, is_local_volume, media, roots, thumbnail, LowPriority};

#[cfg(windows)]
pub fn pick(kind: &str, owner: isize) -> Result<Vec<PathBuf>> {
    // The shell file dialog owns an STA on a dedicated thread. It can use its
    // own modal message loop without running a scan or blocking Tauri IPC.
    std::thread::spawn({
        let kind = kind.to_owned();
        move || windows_support::pick_inner(&kind, owner).map_err(|_| "无法打开文件选择窗口".into())
    })
    .join()
    .map_err(|_| "文件选择已中断")?
}

#[cfg(not(windows))]
pub fn pick(_: &str, _: isize) -> Result<Vec<PathBuf>> {
    Err("本机选择器仅支持 Windows".into())
}
#[cfg(not(windows))]
pub fn roots() -> Vec<PathBuf> {
    Vec::new()
}
#[cfg(not(windows))]
pub fn is_local_volume(_: &Path) -> bool {
    true
}
#[cfg(not(windows))]
pub fn identity(_: &Path) -> Option<String> {
    None
}
#[cfg(not(windows))]
pub fn media(_: &Path) -> (Option<u32>, Option<u32>, Option<u32>) {
    (None, None, None)
}
#[cfg(not(windows))]
pub fn thumbnail(_: &Path) -> Option<String> {
    None
}
#[cfg(not(windows))]
pub struct LowPriority;
#[cfg(not(windows))]
impl LowPriority {
    pub fn new() -> Self {
        Self
    }
}
