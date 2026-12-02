//! Renders a song's cover the way a sync does and writes what the device
//! would show as PNGs, to look at artwork problems:
//! `cargo run --example render_cover -p bettertunes-core -- SONG OUT_DIR`
use bettertunes_core::artwork::{extract, Format};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [song, out] = &args[..] else {
        eprintln!("usage: render_cover SONG OUT_DIR");
        std::process::exit(2);
    };
    let out = std::path::Path::new(out);
    std::fs::create_dir_all(out).unwrap();
    let data = extract(song.as_ref()).expect("no cover in the file");
    std::fs::write(out.join("extracted.bin"), &data).unwrap();
    let cover = image::load_from_memory(&data).expect("cover doesn't decode");
    println!(
        "cover: {}x{}, {} bytes",
        cover.width(),
        cover.height(),
        data.len()
    );
    // The iPod touch 1G's formats, and the video iPod's.
    let touch = |id, size, inset, twiddled, row, offset| Format {
        id,
        width: size,
        height: size,
        inset,
        twiddled,
        background: [0, 0, 0, 0],
        row_alignment: row,
        offset_alignment: offset,
        rgb565: false,
    };
    let mut formats = vec![
        touch(3001, 256, 1, true, 16, 4096),
        touch(3006, 55, 0, false, 1, 1),
    ];
    formats.extend(Format::video_ipod());
    for f in formats {
        let pixels = f.render(&cover);
        let png = decode(&f, &pixels);
        let path = out.join(format!("F{}.png", f.id));
        png.save(&path).unwrap();
        println!("{} ({}x{})", path.display(), f.width, f.height);
    }
}

/// Turns rendered pixels back into an image.
fn decode(f: &Format, pixels: &[u8]) -> image::RgbaImage {
    let stride = (f.width * 2).next_multiple_of(f.row_alignment.max(1));
    image::RgbaImage::from_fn(f.width, f.height, |x, y| {
        let at = if f.twiddled {
            morton(x, y) as usize * 2
        } else {
            (y * stride + x * 2) as usize
        };
        let px = u16::from_le_bytes([pixels[at], pixels[at + 1]]);
        let (r, g, b) = if f.rgb565 {
            ((px >> 11) & 31, (px >> 5) & 63, px & 31)
        } else {
            ((px >> 10) & 31, (px >> 5) & 31, px & 31)
        };
        let g8 = if f.rgb565 {
            (g << 2) as u8
        } else {
            (g << 3) as u8
        };
        image::Rgba([(r << 3) as u8, g8, (b << 3) as u8, 255])
    })
}

fn morton(x: u32, y: u32) -> u32 {
    let spread = |mut v: u32| {
        v &= 0xFFFF;
        v = (v | (v << 8)) & 0x00FF_00FF;
        v = (v | (v << 4)) & 0x0F0F_0F0F;
        v = (v | (v << 2)) & 0x3333_3333;
        (v | (v << 1)) & 0x5555_5555
    };
    spread(y) | (spread(x) << 1)
}
