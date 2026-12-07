/// Full guest framebuffer in the BGRA layout consumed by GPUI.
#[derive(Clone)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub bgra: Vec<u8>,
}

impl Frame {
    pub(super) fn new(width: u16, height: u16) -> Result<Self, &'static str> {
        let pixels = usize::from(width) * usize::from(height);
        if !(1..=8_294_400).contains(&pixels) || width.max(height) > 8192 {
            return Err("pve-console-invalid-display");
        }
        let mut bgra = vec![0; pixels * 4];
        for alpha in bgra.iter_mut().skip(3).step_by(4) {
            *alpha = 255;
        }
        Ok(Self {
            width,
            height,
            bgra,
        })
    }

    pub(super) fn update(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        source: &[u8],
    ) -> Result<(), &'static str> {
        let stride = usize::from(self.width) * 4;
        let row_bytes = usize::from(width) * 4;
        if x > self.width
            || width > self.width - x
            || y > self.height
            || height > self.height - y
            || row_bytes == 0
            || height == 0
            || row_bytes * usize::from(height) != source.len()
        {
            return Err("pve-console-invalid-display");
        }
        let offset = usize::from(y) * stride + usize::from(x) * 4;
        for (row, pixels) in source.chunks_exact(row_bytes).enumerate() {
            let offset = offset + row * stride;
            let destination = &mut self.bgra[offset..offset + row_bytes];
            destination.copy_from_slice(pixels);
            for alpha in destination.iter_mut().skip(3).step_by(4) {
                *alpha = 255;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_preserves_other_rows_and_makes_xrgb_opaque() {
        let mut frame = Frame::new(3, 2).unwrap();
        frame.update(1, 0, 1, 2, &[1, 2, 3, 0, 4, 5, 6, 0]).unwrap();
        assert_eq!(&frame.bgra[4..8], &[1, 2, 3, 255]);
        assert_eq!(&frame.bgra[16..20], &[4, 5, 6, 255]);
        assert_eq!(&frame.bgra[8..12], &[0, 0, 0, 255]);
    }

    #[test]
    fn invalid_dimensions_and_damage_are_rejected_before_writing() {
        assert!(Frame::new(0, 4).is_err());
        assert!(Frame::new(8192, 8192).is_err());
        let mut frame = Frame::new(2, 2).unwrap();
        let before = frame.bgra.clone();
        assert!(frame.update(1, 1, 2, 1, &[0; 8]).is_err());
        assert!(frame.update(0, 0, 2, 2, &[0; 4]).is_err());
        assert_eq!(frame.bgra, before);
    }
}
