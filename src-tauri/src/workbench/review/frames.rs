//! Local frame samples. Nothing is uploaded and no video is transcoded.
use std::path::Path;

#[cfg(windows)]
pub(super) fn extract(path: &Path) -> Vec<Vec<u8>> {
    use windows::{
        core::HSTRING,
        Foundation::TimeSpan,
        Graphics::Imaging::{
            BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform,
            ColorManagementMode, ExifOrientationMode,
        },
        Media::Editing::{MediaClip, MediaComposition, VideoFramePrecision},
        Storage::StorageFile,
        Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() }
        }
    }
    let sample = || -> windows::core::Result<Vec<Vec<u8>>> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        let _apartment = Apartment;
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.join()?;
        let clip = MediaClip::CreateFromFileAsync(&file)?.join()?;
        let ticks = clip.OriginalDuration()?.Duration;
        let composition = MediaComposition::new()?;
        composition.Clips()?.Append(&clip)?;
        let mut frames = Vec::new();
        for percent in [20, 40, 60, 80] {
            let time = TimeSpan {
                Duration: ticks / 100 * percent,
            };
            let image = composition
                .GetThumbnailAsync(time, 48, 32, VideoFramePrecision::NearestFrame)?
                .join()?;
            let decoder = BitmapDecoder::CreateAsync(&image)?.join()?;
            let transform = BitmapTransform::new()?;
            transform.SetScaledWidth(12)?;
            transform.SetScaledHeight(8)?;
            let raw = decoder
                .GetPixelDataTransformedAsync(
                    BitmapPixelFormat::Bgra8,
                    BitmapAlphaMode::Ignore,
                    &transform,
                    ExifOrientationMode::IgnoreExifOrientation,
                    ColorManagementMode::DoNotColorManage,
                )?
                .join()?
                .DetachPixelData()?;
            let pixels = raw
                .chunks_exact(4)
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect::<Vec<u8>>();
            frames.push(pixels);
        }
        Ok(frames)
    };
    sample().unwrap_or_default()
}

#[cfg(not(windows))]
pub(super) fn extract(_: &Path) -> Vec<Vec<u8>> {
    Vec::new()
}

/// Ignore blank frames and require agreement at several positions, never just an intro.
pub(super) fn similar(a: &[Vec<u8>], b: &[Vec<u8>]) -> Option<bool> {
    let useful = |frame: &[u8]| {
        frame.len() == 288
            && frame
                .chunks_exact(3)
                .any(|p| p.iter().zip(frame).any(|(x, y)| x.abs_diff(*y) > 32))
    };
    let mut valid = 0;
    let mut same = 0;
    for (x, y) in a.iter().zip(b) {
        if !useful(x) || !useful(y) {
            continue;
        }
        valid += 1;
        let delta: usize = x.iter().zip(y).map(|(u, v)| u.abs_diff(*v) as usize).sum();
        if delta <= x.len() * 14 {
            same += 1;
        }
    }
    if valid < 3 {
        None
    } else if same >= 3 {
        Some(true)
    } else if same == 0 {
        Some(false)
    } else {
        None
    }
}
