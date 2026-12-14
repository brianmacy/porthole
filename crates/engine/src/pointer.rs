//! The compressed form of a mouse pointer's pixels.

use proto::Cursor;

use crate::{Error, update::LEVEL};

/// Makes the pixels smaller, for [`Cursor::body`].
pub fn pack(pixels: &[u8]) -> Result<Vec<u8>, Error> {
    Ok(zstd::bulk::compress(pixels, LEVEL)?)
}

/// The pixels of a pointer.
pub fn unpack(cursor: &Cursor) -> Result<Vec<u8>, Error> {
    let pixels = zstd::bulk::decompress(&cursor.body, cursor.bytes())?;
    if pixels.len() == cursor.bytes() {
        Ok(pixels)
    } else {
        Err(Error::Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_as_many_pixels_as_promised() {
        let cursor = |pixels: &[u8]| Cursor {
            width: 3,
            height: 2,
            x: 0,
            y: 0,
            body: pack(pixels).unwrap(),
        };
        let pixels: Vec<u8> = (0..24).collect();
        assert_eq!(unpack(&cursor(&pixels)).unwrap(), pixels);
        assert!(unpack(&cursor(&pixels[1..])).is_err());
        assert!(unpack(&cursor(&[0; 1 << 20])).is_err());
        let damaged = Cursor {
            body: vec![1, 2, 3],
            ..cursor(&pixels)
        };
        assert!(unpack(&damaged).is_err());
    }
}
