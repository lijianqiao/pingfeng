//! 生成 exe 图标 assets/pingfeng.ico（形状见 src/ui/app_icon.rs）。改了图标形状或颜色后跑一次，再重新编译：
//!   cargo run --example make_icon
//! 尺寸 16、20、24、32、40、48、64 用 32 位 BMP，256 用 PNG（体积小，Vista 起都认）。
//! 同时在 target\icon\ 下输出各尺寸的 PNG，方便肉眼检查。

#[cfg(windows)]
#[path = "../src/ui/app_icon.rs"]
#[allow(dead_code)]
mod app_icon;

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    const SIZES: [usize; 8] = [16, 20, 24, 32, 40, 48, 64, 256];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let preview = root.join("target").join("icon");
    std::fs::create_dir_all(&preview)?;

    let mut images: Vec<(usize, Vec<u8>)> = Vec::new();
    for size in SIZES {
        let bgra = app_icon::pixels(size, &app_icon::NORMAL);
        let png = png::encode(size, &bgra)?;
        std::fs::write(preview.join(format!("pingfeng-{size}.png")), &png)?;
        let data = if size >= 256 { png } else { bmp_entry(size, &bgra) };
        images.push((size, data));
    }

    // ICONDIR + ICONDIRENTRY × n + 图像数据
    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (size, data) in &images {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        ico.extend_from_slice(&[dim, dim, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(data.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += data.len();
    }
    for (_, data) in &images {
        ico.extend_from_slice(data);
    }
    let out = root.join("assets").join("pingfeng.ico");
    std::fs::write(&out, &ico)?;
    println!("已生成 {}（{} 字节），预览 PNG 在 {}", out.display(), ico.len(), preview.display());
    Ok(())
}

/// 图标里的 BMP：BITMAPINFOHEADER（高度写两倍）+ 自下而上的 BGRA + 全 0 的 AND 掩码（透明靠 alpha）。
#[cfg(windows)]
fn bmp_entry(size: usize, bgra: &[u8]) -> Vec<u8> {
    let mask_row = size.div_ceil(32) * 4;
    let mut v = Vec::new();
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(size as i32).to_le_bytes());
    v.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&((size * size * 4 + mask_row * size) as u32).to_le_bytes());
    v.extend_from_slice(&[0u8; 16]);
    for row in (0..size).rev() {
        v.extend_from_slice(&bgra[row * size * 4..(row + 1) * size * 4]);
    }
    v.extend(std::iter::repeat_n(0u8, mask_row * size));
    v
}

/// 用 WIC 把 BGRA（不预乘）编成 PNG。
#[cfg(windows)]
mod png {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
        WICBitmapEncoderNoCache,
    };
    use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STREAM_SEEK_CUR,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    pub fn encode(size: usize, bgra: &[u8]) -> windows::core::Result<Vec<u8>> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let bmp = f.CreateBitmapFromMemory(
                size as u32,
                size as u32,
                &GUID_WICPixelFormat32bppBGRA,
                (size * 4) as u32,
                bgra,
            )?;
            let stream = CreateStreamOnHGlobal(Default::default(), true)?;
            let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.ok_or_else(windows::core::Error::empty)?;
            frame.Initialize(None)?;
            frame.SetSize(size as u32, size as u32)?;
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WriteSource(&bmp, std::ptr::null())?;
            frame.Commit()?;
            enc.Commit()?;
            // 写了多少：流的当前位置（HGLOBAL 的大小会向上取整，不能用）
            let mut pos = 0u64;
            stream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos))?;
            let n = pos as usize;
            let h = GetHGlobalFromStream(&stream)?;
            let p = GlobalLock(h) as *const u8;
            let out = std::slice::from_raw_parts(p, n).to_vec();
            let _ = GlobalUnlock(h);
            Ok(out)
        }
    }
}
