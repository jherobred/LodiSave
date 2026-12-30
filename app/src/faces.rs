use windows::{
    core::{HSTRING, Result},
    Graphics::Imaging::*,
    Media::FaceAnalysis::FaceDetector,
    Storage::{FileAccessMode, StorageFile},
};

pub fn detect(path: &str) -> Result<u32> {
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.join()?;
    let stream = file.OpenAsync(FileAccessMode::Read)?.join()?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
    let transform = BitmapTransform::new()?;
    let (w, h) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
    let scale = (1024.0 / w.max(h) as f64).min(1.0);
    transform.SetScaledWidth(((w as f64 * scale) as u32).max(1))?;
    transform.SetScaledHeight(((h as f64 * scale) as u32).max(1))?;
    let image = decoder.GetSoftwareBitmapTransformedAsync(
        BitmapPixelFormat::Gray8, BitmapAlphaMode::Ignore, &transform,
        ExifOrientationMode::RespectExifOrientation, ColorManagementMode::DoNotColorManage,
    )?.join()?;
    let detector = FaceDetector::CreateAsync()?.join()?;
    detector.DetectFacesAsync(&image)?.join()?.Size()
}
