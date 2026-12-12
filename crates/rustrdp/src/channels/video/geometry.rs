//! MS-RDPEGT 2.2.1.1. The tracked rectangle is relative to its parent;
//! visible rectangles are relative to that tracked rectangle.
use super::{Action, Error, Reader, Result, Update, event, u64_le};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Geometry {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
    pub clips: Vec<[i64; 4]>,
}

fn rect(reader: &mut Reader<'_>) -> Result<[i64; 4]> {
    let mut result = [0; 4];
    for value in &mut result {
        *value = i64::from(reader.u32_le()? as i32);
    }
    Ok(result)
}

pub(super) fn receive(mut reader: Reader<'_>) -> Result<Vec<Action>> {
    let version = reader.u32_le()?;
    let id = u64_le(&mut reader)?;
    let update = reader.u32_le()?;
    if version != 1 || !matches!(update, 1 | 2) {
        return Ok(Vec::new());
    }
    if update == 2 {
        return Ok(vec![event(Update::Geometry(id, None))]);
    }
    reader.skip(4)?;
    let window = u64_le(&mut reader)?;
    let [left, top, right, bottom] = rect(&mut reader)?;
    let [x, y, ..] = rect(&mut reader)?;
    if right <= left || bottom <= top || reader.u32_le()? != 2 {
        return Err(Error::Invalid("video geometry"));
    }
    let size = reader.u32_le()? as usize;
    let clips = regions(Reader::new(reader.take(size)?), window != 0)?;
    if reader.remaining_len() > 1 {
        return Err(Error::Invalid("video geometry length"));
    }
    let geometry = Geometry {
        x: x + left,
        y: y + top,
        width: right - left,
        height: bottom - top,
        clips,
    };
    Ok(vec![event(Update::Geometry(id, Some(geometry)))])
}

fn regions(mut reader: Reader<'_>, window: bool) -> Result<Vec<[i64; 4]>> {
    if reader.is_empty() {
        return Ok(Vec::new());
    }
    if reader.u32_le()? != 32 || reader.u32_le()? != 1 {
        return Err(Error::Invalid("video region header"));
    }
    let count = reader.u32_le()? as usize;
    let bytes = reader.u32_le()? as usize;
    let [l, t, r, b] = rect(&mut reader)?;
    if count > 4096 || reader.remaining_len() != count * 16 || (bytes != 0 && bytes != count * 16) {
        return Err(Error::Invalid("video region length"));
    }
    let mut clips = Vec::with_capacity(count);
    let mut intersects = !window;
    let mut previous = None;
    for _ in 0..count {
        let [x, y, right, bottom] = rect(&mut reader)?;
        // RGNDATA contains sorted, non-overlapping bands. This also bounds
        // the total work for a heavily occluded or untrusted presentation.
        if x >= right
            || y >= bottom
            || previous.is_some_and(|(py, pr, pb)| {
                if y == py {
                    x < pr || bottom != pb
                } else {
                    y < pb
                }
            })
        {
            return Err(Error::Invalid("video region bands"));
        }
        previous = Some((y, right, bottom));
        intersects |= x < r && y < b && right > l && bottom > t;
        clips.push([x, y, right, bottom]);
    }
    if !intersects {
        clips.clear()
    }
    Ok(clips)
}
