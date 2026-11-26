//! Software rasteriser: RGBA surface, rectangle/line drawing and a bitmap font.

use ferrum_image::{Image, encode_png};

pub fn rgba(c: u32) -> [u8; 4] { [(c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8] }

pub struct Raster { pub width: usize, pub height: usize, pub pixels: Vec<u8> }
impl Raster {
    pub fn new(width: usize, height: usize, background: u32) -> Self {
        let mut pixels = vec![0u8; width * height * 4];
        let c = rgba(background);
        for px in pixels.chunks_exact_mut(4) { px.copy_from_slice(&c); }
        Self { width, height, pixels }
    }
    pub fn set(&mut self, x: i32, y: i32, color: u32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 { return; }
        let i = ((y as usize) * self.width + x as usize) * 4;
        let src = rgba(color);
        let dst = &mut self.pixels[i..i + 4];
        let a = src[3] as u16;
        for j in 0..3 { dst[j] = ((src[j] as u16 * a + dst[j] as u16 * (255 - a)) / 255) as u8; }
        dst[3] = ((a + dst[3] as u16 * (255 - a)) / 255) as u8;
    }
    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        for yy in y..y + h { for xx in x..x + w { self.set(xx, yy, color); } }
    }
    pub fn border(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32, thickness: i32) {
        self.rect(x, y, w, thickness, color);
        self.rect(x, y + h - thickness, w, thickness, color);
        self.rect(x, y, thickness, h, color);
        self.rect(x + w - thickness, y, thickness, h, color);
    }
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        let mut x = x0; let mut y = y0;
        let dx = (x1 - x0).abs(); let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 }; let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.set(x, y, color);
            if x == x1 && y == y1 { break; }
            let e2 = 2 * err;
            if e2 >= dy { err += dy; x += sx; }
            if e2 <= dx { err += dx; y += sy; }
        }
    }
    pub fn image(&mut self, x: i32, y: i32, img: &Image) {
        for row in 0..img.height {
            for col in 0..img.width {
                let p = img.get(col, row);
                if p[3] == 0 { continue; }
                let c = (p[3] as u32) << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32;
                self.set(x + col as i32, y + row as i32, c);
            }
        }
    }
    pub fn text(&mut self, x: i32, y: i32, text: &str, color: u32, size: f32, bold: bool) {
        let scale = (size / 8.0).max(1.0);
        let mut cx = x;
        for ch in text.chars() {
            let glyph = glyph(ch);
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..5 {
                    if bits & (1 << (4 - col)) != 0 {
                        let px = cx + (col as f32 * scale) as i32;
                        let py = y + (row as f32 * scale) as i32;
                        let w = (scale * 0.8).ceil().max(1.0) as i32;
                        self.rect(px, py, w, w, color);
                        if bold { self.rect(px + 1, py, w, w, color); }
                    }
                }
            }
            cx += (6.0 * scale) as i32;
        }
    }
    pub fn text_width(&self, text: &str, size: f32) -> i32 { (text.chars().count() as f32 * 6.0 * (size / 8.0).max(1.0)) as i32 }
    pub fn to_image(&self) -> Image {
        let mut img = Image::new(self.width, self.height);
        img.data.copy_from_slice(&self.pixels);
        img
    }
    pub fn save_png(&self, path: &str) -> std::io::Result<()> { std::fs::write(path, encode_png(&self.to_image())) }
}

// 5x7 bitmap font. Each byte is one scanline, bit 4 is the leftmost pixel.
const FONT: &[(char, [u8; 7])] = &[
    (' ', [0;7]), ('!', [0,0,4,4,4,0,4]), ('"', [10,10,0,0,0,0,0]),
    ('#', [10,10,31,10,31,10,10]), ('$', [4,15,20,14,5,30,4]), ('%', [24,25,2,4,8,19,3]),
    ('&', [12,18,20,8,21,18,13]), ('\'', [4,4,0,0,0,0,0]), ('(', [2,4,8,8,8,4,2]),
    (')', [8,4,2,2,2,4,8]), ('*', [0,4,21,14,21,4,0]), ('+', [0,4,4,31,4,4,0]),
    (',', [0,0,0,0,4,4,8]), ('-', [0,0,0,31,0,0,0]), ('.', [0,0,0,0,0,4,4]),
    ('/', [1,1,2,4,8,16,16]), ('0', [14,17,19,21,25,17,14]), ('1', [4,12,4,4,4,4,14]),
    ('2', [14,17,1,2,4,8,31]), ('3', [30,1,1,14,1,1,30]), ('4', [2,6,10,18,31,2,2]),
    ('5', [31,16,16,30,1,1,30]), ('6', [14,16,16,30,17,17,14]), ('7', [31,1,2,4,8,8,8]),
    ('8', [14,17,17,14,17,17,14]), ('9', [14,17,17,15,1,1,14]), (':', [0,4,4,0,4,4,0]),
    (';', [0,4,4,0,4,4,8]), ('<', [2,4,8,16,8,4,2]), ('=', [0,0,31,0,31,0,0]),
    ('>', [8,4,2,1,2,4,8]), ('?', [14,17,1,2,4,0,4]), ('@', [14,17,1,13,21,21,14]),
    ('A', [14,17,17,31,17,17,17]), ('B', [30,17,17,30,17,17,30]), ('C', [14,17,16,16,16,17,14]),
    ('D', [30,17,17,17,17,17,30]), ('E', [31,16,16,30,16,16,31]), ('F', [31,16,16,30,16,16,16]),
    ('G', [14,17,16,19,17,17,15]), ('H', [17,17,17,31,17,17,17]), ('I', [14,4,4,4,4,4,14]),
    ('J', [7,2,2,2,2,18,12]), ('K', [17,18,20,24,20,18,17]), ('L', [16,16,16,16,16,16,31]),
    ('M', [17,27,21,21,17,17,17]), ('N', [17,25,21,19,17,17,17]), ('O', [14,17,17,17,17,17,14]),
    ('P', [30,17,17,30,16,16,16]), ('Q', [14,17,17,17,21,18,13]), ('R', [30,17,17,30,20,18,17]),
    ('S', [15,16,16,14,1,1,30]), ('T', [31,4,4,4,4,4,4]), ('U', [17,17,17,17,17,17,14]),
    ('V', [17,17,17,17,17,10,4]), ('W', [17,17,17,21,21,27,17]), ('X', [17,17,10,4,10,17,17]),
    ('Y', [17,17,10,4,4,4,4]), ('Z', [31,1,2,4,8,16,31]), ('[', [14,8,8,8,8,8,14]),
    ('\\', [16,8,8,4,2,2,1]), (']', [14,2,2,2,2,2,14]), ('^', [4,10,17,0,0,0,0]),
    ('_', [0,0,0,0,0,0,31]), ('`', [4,2,0,0,0,0,0]),
    ('a', [0,0,14,1,15,17,15]), ('b', [16,16,30,17,17,17,30]), ('c', [0,0,15,16,16,16,15]),
    ('d', [1,1,15,17,17,17,15]), ('e', [0,0,14,17,31,16,15]), ('f', [6,9,8,31,8,8,8]),
    ('g', [0,15,17,17,15,1,14]), ('h', [16,16,30,17,17,17,17]), ('i', [4,0,12,4,4,4,14]),
    ('j', [2,0,6,2,2,18,12]), ('k', [16,16,18,20,24,20,18]), ('l', [12,4,4,4,4,4,14]),
    ('m', [0,0,26,21,21,21,21]), ('n', [0,0,30,17,17,17,17]), ('o', [0,0,14,17,17,17,14]),
    ('p', [0,30,17,17,30,16,16]), ('q', [0,15,17,17,15,1,1]), ('r', [0,0,22,25,16,16,16]),
    ('s', [0,0,15,16,14,1,30]), ('t', [8,8,31,8,8,9,6]), ('u', [0,0,17,17,17,19,13]),
    ('v', [0,0,17,17,17,10,4]), ('w', [0,0,17,17,21,27,17]), ('x', [0,0,17,10,4,10,17]),
    ('y', [0,17,17,15,1,1,14]), ('z', [0,0,31,2,4,8,31]), ('{', [2,4,4,8,4,4,2]),
    ('|', [4,4,4,4,4,4,4]), ('}', [8,4,4,2,4,4,8]), ('~', [0,0,0,10,0,0,0]),
];
fn glyph(c: char) -> [u8; 7] {
    FONT.iter().find(|(ch, _)| *ch == c).map(|(_, g)| *g)
        .unwrap_or([14, 17, 1, 2, 4, 0, 4]) // '?' for unsupported characters
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raster_drawing() {
        let mut r = Raster::new(40, 20, 0xffffffff);
        r.rect(2, 2, 10, 10, 0xff112233);
        assert_eq!(r.pixels[(2 * 40 + 2) * 4..(2 * 40 + 2) * 4 + 3], [0x11, 0x22, 0x33]);
        r.text(1, 1, "Hi", 0xff000000, 8.0, false);
        r.save_png("/tmp/ferrum-render-test.png").unwrap();
    }
}
