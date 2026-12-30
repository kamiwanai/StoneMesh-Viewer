//! fbx-rs 0.1.4 only accepts 7-bit text inside Properties70. On that
//! particular failure retry with ASCII placeholders in property strings.
//! Leave dedicated texture filename nodes, geometry, arrays and blobs intact.
fn scrub(s: &mut [u8]) {
    for c in s {
        if *c == 0 || !c.is_ascii() {
            *c = b'_';
        }
    }
}
fn number(data: &[u8], start: usize, width: usize) -> Option<usize> {
    let mut bytes = [0; 8];
    bytes[..width].copy_from_slice(data.get(start..start.checked_add(width)?)?);
    usize::try_from(u64::from_le_bytes(bytes)).ok()
}
fn properties(mut data: &mut [u8]) -> Option<()> {
    while let Some((&mut ty, rest)) = data.split_first_mut() {
        let skip = match ty {
            b'S' | b'R' => {
                let len = number(rest, 0, 4)?;
                let end = 4 + len;
                if ty == b'S' {
                    scrub(rest.get_mut(4..end)?);
                }
                end
            }
            b'Y' => 2,
            b'C' | b'B' => 1,
            b'I' | b'F' => 4,
            b'L' | b'D' => 8,
            b'f' | b'd' | b'l' | b'i' | b'b' | b'c' => 12 + number(rest, 8, 4)?,
            _ => return None,
        };
        data = rest.get_mut(skip..)?;
    }
    Some(())
}
pub fn retry_bytes(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = data.to_vec();
    if !data.starts_with(b"Kaydara FBX Binary  \0\x1a\0") {
        for line in out.split_mut(|c| *c == b'\n') {
            let trimmed = line.trim_ascii_start();
            if trimmed.starts_with(b"P:") || trimmed.starts_with(b"Property:") {
                let mut quoted = false;
                for c in line {
                    if *c == b'"' {
                        quoted = !quoted;
                    } else if quoted && !c.is_ascii() {
                        *c = b'_';
                    }
                }
            }
        }
        return Some(out);
    }
    let width = if number(data, 23, 4)? >= 7500 { 8 } else { 4 };
    let header = width * 3 + 1;
    let mut offset = 27;
    let mut depth = 0usize;
    while offset + header <= data.len() {
        let end = number(data, offset, width)?;
        if end == 0 {
            if depth == 0 {
                break;
            }
            depth -= 1;
            offset += header;
            continue;
        }
        let length = number(data, offset + 2 * width, width)?;
        let name = offset + header;
        let start = name + data[name - 1] as usize;
        let next = start.checked_add(length)?;
        if next > end || end > data.len() {
            return None;
        }
        if matches!(&data[name..start], b"P" | b"Property") {
            properties(&mut out[start..next])?;
        }
        if next < end {
            depth += 1;
        }
        offset = next;
    }
    Some(out)
}
#[cfg(test)]
mod tests {
    #[test]
    fn changes_properties_only() {
        let data = " P: \"Метка\", \"KString\"\n FileName: \"дом.png\"";
        let fixed = super::retry_bytes(data.as_bytes()).unwrap();
        assert_eq!(fixed.len(), data.len());
        assert!(fixed.ends_with("дом.png\"".as_bytes()));
        assert!(fixed[..16].is_ascii());
    }
}
