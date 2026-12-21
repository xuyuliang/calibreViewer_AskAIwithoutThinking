//! 内置图标：从 `assets/icon.ico` 解码成 RGBA，供托盘 `Icon::from_rgba` 使用。
//!
//! 只支持我们自己生成的那种 ICO 格式（单帧、32bpp、BI_RGB、带 AND mask），
//! 不做通用 ICO 解码器。这样 exe 资源图标与托盘图标来自同一份字节，无需运行时
//! 读取外部文件。

/// `assets/icon.ico` 的原始字节（编译期嵌入）。
pub const ICO_BYTES: &[u8] = include_bytes!("../assets/icon.ico");

/// 解码后的图标：`(rgba, width, height)`，逐行自上而下。
#[derive(Debug, Clone)]
pub struct DecodedIcon {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

fn u16le(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(off)?, *b.get(off + 1)?]))
}

fn u32le(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(off)?,
        *b.get(off + 1)?,
        *b.get(off + 2)?,
        *b.get(off + 3)?,
    ]))
}

pub fn decode_ico(bytes: &[u8]) -> Result<DecodedIcon, String> {
    if bytes.len() < 6 {
        return Err("ICO 太短".into());
    }
    let kind = u16le(bytes, 2).ok_or("ICO 头不完整")?;
    let count = u16le(bytes, 4).ok_or("ICO 头不完整")?;
    if kind != 1 || count == 0 {
        return Err(format!("不是 ICO 文件 (type={kind}, count={count})"));
    }

    // 取第一帧
    let entry = 6;
    let width = match bytes[entry] {
        0 => 256u32,
        w => w as u32,
    };
    let height = match bytes[entry + 1] {
        0 => 256u32,
        h => h as u32,
    };
    let bit_count = u16le(bytes, entry + 6).ok_or("条目截断")?;
    let size = u32le(bytes, entry + 8).ok_or("条目截断")? as usize;
    let offset = u32le(bytes, entry + 12).ok_or("条目截断")? as usize;
    if bit_count != 32 {
        return Err(format!("只支持 32bpp 图标，实际 {bit_count}bpp"));
    }
    let image = bytes
        .get(offset..offset + size)
        .ok_or("图像数据越界")?;
    if image.len() < 40 {
        return Err("缺少 BITMAPINFOHEADER".into());
    }
    let bi_size = u32le(image, 0).ok_or("头部截断")? as usize;
    let compression = u32le(image, 16).ok_or("头部截断")?;
    if bi_size < 40 || compression != 0 {
        return Err(format!("只支持 BI_RGB 位图，compression={compression}"));
    }
    let pixels = image.get(bi_size..).ok_or("缺少像素数据")?;

    let w = width as usize;
    let h = height as usize;
    let row_bytes = w * 4;
    if pixels.len() < row_bytes * h {
        return Err("像素数据不足".into());
    }

    let mut rgba = vec![0u8; row_bytes * h];
    for y in 0..h {
        // ICO 的 XOR 位图自下而上存储；alpha 通道已含透明度（AND mask 仅作回退）。
        let src_row = h - 1 - y;
        let src = &pixels[src_row * row_bytes..(src_row + 1) * row_bytes];
        let dst = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w {
            let s = &src[x * 4..x * 4 + 4]; // BGRA
            let d = &mut dst[x * 4..x * 4 + 4];
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }
    Ok(DecodedIcon {
        rgba,
        width,
        height,
    })
}

/// 解码内置图标。
pub fn load_builtin() -> Result<DecodedIcon, String> {
    decode_ico(ICO_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_icon_decodes() {
        let icon = load_builtin().expect("decode builtin icon");
        assert_eq!((icon.width, icon.height), (32, 32));
        assert_eq!(icon.rgba.len(), 32 * 32 * 4);
        // 中心附近应是不透明像素（白色斜杠穿过中心）
        let cx = 16usize;
        let cy = 16usize;
        let i = (cy * 32 + cx) * 4;
        assert_eq!(icon.rgba[i + 3], 255, "中心像素应不透明");
        // 四角透明
        assert_eq!(icon.rgba[3], 0, "左上角应透明");
        assert_eq!(icon.rgba[(31 * 32 + 31) * 4 + 3], 0, "右下角应透明");
    }
}
